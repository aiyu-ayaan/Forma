//! Live connection between the window and one running device.

use crate::engine::{Control, LAYOUTS, Layout, Running};
use anyhow::{Context as _, Result};
use eframe::egui::{ColorImage, Context, Pos2};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// Longest side of the frames that the engine sends.
const SIDE: u32 = 1200;

pub enum Action {
    Touch {
        at: Pos2,
        down: bool,
    },
    Key(&'static str),
    Text(String),
    Layout(usize),
    /// Quarter turns to the left; negative turns to the right.
    Rotate(i32),
    Pose([f32; 3]),
    Copy(String),
    Paste,
    Screenshot(PathBuf),
    Stop,
}

#[derive(Default)]
pub struct View {
    /// Newest frame that the window has not taken yet.
    pub frame: Option<ColorImage>,
    /// Quarter turns of the picture against the upright screen.
    turned: i32,
    /// Quarter turns of the device itself, to the left.
    held: i32,
    pub layout: usize,
    /// The picture changed its size, maybe because another program set a layout.
    resized: bool,
    pub booted: bool,
    /// At least one picture arrived.
    pub shown: bool,
    pub message: Option<String>,
    pub closed: bool,
    /// Text from the clipboard of the device, after `Paste`.
    pub clipboard: Option<String>,
}

impl View {
    /// Something about the device is not known yet.
    fn waits(&self) -> bool {
        !self.booted || self.resized
    }
}

pub struct Session {
    pub running: Running,
    pub view: Arc<Mutex<View>>,
    actions: UnboundedSender<Action>,
}

impl Session {
    pub fn open(runtime: &tokio::runtime::Handle, ctx: Context, running: Running) -> Self {
        let view = Arc::new(Mutex::new(View::default()));
        let (actions, received) = unbounded_channel();
        // The picture and the input use separate connections, so neither waits for the other.
        runtime.spawn(picture(running.clone(), view.clone(), ctx.clone()));
        runtime.spawn(input(running.clone(), view.clone(), ctx, received));
        Self { running, view, actions }
    }

    /// False when the engine is no longer connected.
    pub fn send(&self, action: Action) -> bool {
        self.actions.send(action).is_ok()
    }
}

async fn picture(running: Running, view: Arc<Mutex<View>>, ctx: Context) {
    let run = async {
        let mut control = Control::connect(&running).await?;
        let mut frames = control.screen(SIDE).await?;
        let mut last = [0; 2];
        while let Some(image) = frames.message().await? {
            let Some(format) = image.format else { continue };
            let size = [format.width as usize, format.height as usize];
            if size[0] * size[1] == 0 || image.image.len() != size[0] * size[1] * 3 {
                continue;
            }
            let frame = ColorImage::from_rgb(size, &image.image);
            {
                let mut v = view.lock().unwrap();
                v.frame = Some(frame);
                v.resized |= last != size;
                last = size;
                v.shown = true;
                v.held = format.rotation.map_or(0, |r| (r.z_axis / 90.0).round() as i32);
                v.turned = format.rotation.map_or(0, |r| r.rotation);
            }
            ctx.request_repaint();
            if Arc::strong_count(&view) <= 2 {
                break;
            }
        }
        anyhow::Ok(())
    };
    let result = run.await;
    let mut v = view.lock().unwrap();
    v.closed = true;
    // An engine that stops cuts the stream; that is no error once pictures have arrived.
    v.message = Some(match result {
        Err(_) if !v.shown => format!("{} stopped before its screen could open. Start it again", running.name),
        _ => format!("{} stopped", running.name),
    });
    ctx.request_repaint();
}

async fn input(running: Running, view: Arc<Mutex<View>>, ctx: Context, mut actions: UnboundedReceiver<Action>) {
    let mut control = match Control::connect(&running).await {
        Ok(c) => c,
        Err(e) => {
            view.lock().unwrap().message = Some(format!("{e:#}"));
            return ctx.request_repaint();
        }
    };
    let mut quarter = None;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut waiting = None;
    loop {
        let action = match waiting.take() {
            Some(a) => a,
            None => tokio::select! {
                a = actions.recv() => match a { Some(a) => a, None => return },
                _ = tick.tick(), if view.lock().unwrap().waits() => {
                    // While the engine loads a saved state it can drop a question without an answer.
                    if in_time(4, look(&mut control, &view)).await.is_err() {
                        eprintln!("The engine did not answer yet, asking again");
                        let mut v = view.lock().unwrap();
                        v.resized |= v.booted;
                    }
                    ctx.request_repaint();
                    continue;
                }
            },
        };
        let mut action = action;
        // A finger that moves faster than the engine answers: only the newest place counts.
        while let Action::Touch { down: true, .. } = action {
            match actions.try_recv() {
                Ok(next @ Action::Touch { down: true, .. }) => action = next,
                Ok(other) => {
                    waiting = Some(other);
                    break;
                }
                Err(_) => break,
            }
        }
        // The stop may take long, because it saves. Nothing else may hold up the buttons.
        let limit = if matches!(action, Action::Stop) { 120 } else { 10 };
        if let Err(e) = in_time(limit, act(&mut control, action, &view, &mut quarter)).await {
            view.lock().unwrap().message = Some(format!("{e:#}"));
        }
        ctx.request_repaint();
    }
}

async fn in_time(seconds: u64, work: impl Future<Output = Result<()>>) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(seconds), work).await.context("The engine does not answer")?
}

/// Learns what the window does not know yet.
async fn look(control: &mut Control, view: &Mutex<View>) -> Result<()> {
    if view.lock().unwrap().booted {
        view.lock().unwrap().resized = false;
        let layout = control.layout().await?;
        view.lock().unwrap().layout = layout;
    } else if control.booted().await? {
        // After a crash Android can still have the size of another layout.
        let layout = control.layout().await.unwrap_or(0);
        let _ = control.set_layout(layout).await;
        // A saved state can come from a turned device.
        control.rotate(0).await?;
        let mut v = view.lock().unwrap();
        (v.layout, v.booted) = (layout, true);
    }
    Ok(())
}

async fn act(control: &mut Control, action: Action, view: &Mutex<View>, quarter: &mut Option<i32>) -> Result<()> {
    match action {
        Action::Touch { at, down } => {
            let (x, y) = {
                let v = view.lock().unwrap();
                device_point(at, v.turned, v.layout)
            };
            if !down {
                // Android ignores a tap whose press and release arrive at the same moment.
                control.touch(x, y, true).await?;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            control.touch(x, y, down).await
        }
        Action::Key(k) => control.key(k).await,
        Action::Text(t) => control.text(&t).await,
        Action::Layout(l) => {
            control.set_layout(l).await?;
            view.lock().unwrap().layout = l;
            Ok(())
        }
        Action::Rotate(turn) => {
            // A device from a saved state can already be turned.
            let held = quarter.unwrap_or_else(|| view.lock().unwrap().held);
            control.rotate(quarter.insert((held + turn).rem_euclid(4)).to_owned()).await
        }
        Action::Pose(degrees) => {
            *quarter = None;
            control.pose(degrees).await
        }
        Action::Copy(text) => control.copy(text).await,
        Action::Paste => {
            let text = control.paste().await?;
            view.lock().unwrap().clipboard = Some(text);
            Ok(())
        }
        Action::Screenshot(path) => {
            let png = control.screenshot().await?;
            tokio::fs::write(&path, png).await?;
            view.lock().unwrap().message = Some(format!("Saved {}", path.display()));
            Ok(())
        }
        Action::Stop => control.shut_down().await,
    }
}

/// From a place in the picture (0 to 1) to pixels of the upright screen.
fn device_point(at: Pos2, turned: i32, layout: usize) -> (i32, i32) {
    let Layout { width: w, height: h, .. } = LAYOUTS[layout.min(LAYOUTS.len() - 1)];
    let (u, v) = match turned {
        1 => (1.0 - at.y, at.x),
        2 => (1.0 - at.x, 1.0 - at.y),
        3 => (at.y, 1.0 - at.x),
        _ => (at.x, at.y),
    };
    let pixel = |part: f32, size: i32| ((part * size as f32) as i32).clamp(0, size - 1);
    (pixel(u, w), pixel(v, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touches_stay_on_the_screen_and_follow_the_layout() {
        assert_eq!(device_point(Pos2::new(0.5, 0.5), 0, 0), (540, 1200));
        assert_eq!(device_point(Pos2::new(1.0, 1.0), 0, 3), (1919, 1199));
        assert_eq!(device_point(Pos2::new(-1.0, 2.0), 0, 0), (0, 2399));
    }
}
