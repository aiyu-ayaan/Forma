//! What an app shows and how it fails, as Android itself reports it. For AI agents and tests.

use crate::engine::{Running, adb};
use anyhow::{Context, Result, bail};
use roxmltree::Document;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    pub text: String,
    pub id: String,
    pub description: String,
    pub class: String,
    /// Left, top, right, bottom in pixels of the screen as it is turned now.
    pub bounds: [i32; 4],
    /// For example `clickable` or `checked`.
    pub states: Vec<&'static str>,
}

impl Element {
    pub fn json(&self) -> Value {
        let mut out = json!({"class": self.class, "bounds": self.bounds});
        for (key, value) in [("text", &self.text), ("id", &self.id), ("description", &self.description)] {
            if !value.is_empty() {
                out[key] = json!(value);
            }
        }
        if !self.states.is_empty() {
            out["states"] = json!(self.states);
        }
        out
    }

    fn centre(&self) -> [i32; 2] {
        let [left, top, right, bottom] = self.bounds;
        [(left + right) / 2, (top + bottom) / 2]
    }
}

/// Which element is meant. Everything that is given must fit.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    pub text: Option<String>,
    pub id: Option<String>,
    pub description: Option<String>,
}

impl Wanted {
    fn check(&self) -> Result<()> {
        let mut given = [&self.text, &self.id, &self.description].into_iter().flatten().peekable();
        if given.peek().is_none() || given.any(|v| v.trim().is_empty()) {
            bail!("Give the text, the id or the description of the element");
        }
        Ok(())
    }

    /// Elements that fit exactly, or else those that contain the words.
    fn find<'a>(&self, all: &'a [Element]) -> Vec<&'a Element> {
        let fitting = |same: fn(&str, &str) -> bool| -> Vec<&'a Element> {
            let fits = |want: &Option<String>, have: &str| want.as_ref().is_none_or(|w| same(have, w));
            // `com.example:id/send` also answers to `send`.
            let id = |have: &str| {
                let short = have.rsplit_once('/').map(|(_, short)| short);
                self.id.as_deref().is_none_or(|w| have == w || short == Some(w))
            };
            let fit = |e: &&Element| id(&e.id) && fits(&self.text, &e.text) && fits(&self.description, &e.description);
            all.iter().filter(fit).collect()
        };
        let exact = fitting(|have, want| have == want);
        if !exact.is_empty() {
            return exact;
        }
        fitting(|have, want| have.to_lowercase().contains(&want.to_lowercase()))
    }
}

/// The elements on the screen that say something or react to a touch, in the order of Android.
pub fn screen(r: &Running) -> Result<Vec<Element>> {
    const END: &str = "</hierarchy>";
    let mut answer = String::new();
    // Android refuses while something moves, so a few attempts are normal.
    for _ in 0..4 {
        let out = adb(r, &["exec-out", "uiautomator dump --compressed /dev/tty 2>&1"])?;
        answer = String::from_utf8_lossy(&out).into_owned();
        if let (Some(from), Some(to)) = (answer.find("<?xml"), answer.rfind(END)) {
            return read(&answer[from..to + END.len()]);
        }
    }
    bail!("Android did not list the elements, often because the screen keeps moving: {}", answer.trim())
}

fn read(xml: &str) -> Result<Vec<Element>> {
    const STATES: [&str; 8] =
        ["clickable", "long-clickable", "scrollable", "checkable", "checked", "selected", "focused", "password"];
    let doc = Document::parse(xml).context("Android's list of elements is damaged")?;
    let elements = doc.descendants().filter(|n| n.has_tag_name("node")).filter_map(|n| {
        let get = |name| n.attribute(name).unwrap_or_default().to_string();
        let mut states: Vec<_> = STATES.into_iter().filter(|s| n.attribute(*s) == Some("true")).collect();
        if n.attribute("enabled") == Some("false") {
            states.push("disabled");
        }
        let element = Element {
            text: get("text"),
            id: get("resource-id"),
            description: get("content-desc"),
            class: get("class").rsplit('.').next().unwrap_or_default().into(),
            bounds: bounds(n.attribute("bounds")?)?,
            states,
        };
        let [left, top, right, bottom] = element.bounds;
        let says = [&element.text, &element.id, &element.description].iter().any(|t| !t.is_empty());
        ((says || !element.states.is_empty()) && left < right && top < bottom).then_some(element)
    });
    Ok(elements.collect())
}

/// From `[0,84][1080,231]`.
fn bounds(text: &str) -> Option<[i32; 4]> {
    let numbers: Vec<i32> = text.split(['[', ']', ',']).filter_map(|n| n.parse().ok()).collect();
    numbers.try_into().ok()
}

/// Waits until the element is there, or with `gone` until it is not. Returns what fits.
pub fn wait(r: &Running, wanted: &Wanted, gone: bool, limit: Duration) -> Result<Vec<Element>> {
    wanted.check()?;
    let began = Instant::now();
    loop {
        let seen = screen(r);
        let late = began.elapsed() >= limit;
        match seen {
            Ok(all) => {
                let found: Vec<Element> = wanted.find(&all).into_iter().cloned().collect();
                if found.is_empty() == gone {
                    return Ok(found);
                }
                if late && gone {
                    bail!("The element is still there after {} seconds", limit.as_secs());
                }
                if late {
                    let texts = all.iter().flat_map(|e| [&e.text, &e.description]).filter(|t| !t.is_empty());
                    let texts: Vec<_> = texts.take(30).map(String::as_str).collect();
                    bail!("No such element after {} seconds. On the screen: {}", limit.as_secs(), texts.join(" | "));
                }
            }
            // A screen that moves counts as "not yet".
            Err(e) if late => return Err(e),
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Waits for the element and touches its middle. `number` chooses one if several fit, counted from 0.
pub fn tap(r: &Running, wanted: &Wanted, number: Option<usize>, long: bool, limit: Duration) -> Result<Element> {
    let found = wait(r, wanted, false, limit)?;
    let element = match (number, &found[..]) {
        (None, [one]) => one,
        (None, many) => {
            let list: Vec<_> = many.iter().map(|e| e.json().to_string()).collect();
            bail!("{} elements fit. Choose one with number, counted from 0: {}", many.len(), list.join(", "))
        }
        (Some(n), all) => all.get(n).with_context(|| format!("Only {} elements fit", all.len()))?,
    };
    let [x, y] = element.centre().map(|p| p.to_string());
    // Android's own command counts in the screen as it is turned, like the bounds do.
    adb(r, &["shell", "input", "swipe", &x, &y, &x, &y, if long { "800" } else { "60" }])?;
    Ok(element.clone())
}

/// The newest crashes and apps that did not answer. Android keeps them also after a restart. Newest first.
pub fn crashes(r: &Running, package: Option<&str>, most: usize) -> Result<Vec<Value>> {
    let out = adb(r, &["shell", "dumpsys", "dropbox", "--print"])?;
    let mut all = read_crashes(&String::from_utf8_lossy(&out), package);
    all.reverse();
    all.truncate(most);
    Ok(all)
}

fn read_crashes(dump: &str, package: Option<&str>) -> Vec<Value> {
    /// A stack trace says what matters at its top.
    const LINES: usize = 60;
    let reports = dump.split("\n========================================\n").filter_map(|entry| {
        let (head, body) = entry.trim_start().split_once('\n')?;
        // Like `2026-12-27 10:00:00 data_app_crash (text, 1024 bytes)`.
        let mut words = head.split(' ');
        let (day, time, tag) = (words.next()?, words.next()?, words.next()?);
        let ends = [("native_crash", "native crash"), ("crash", "crash"), ("anr", "not answering")];
        let (_, kind) = ends.into_iter().find(|(end, _)| tag.ends_with(end))?;
        let process = body.lines().find_map(|l| l.strip_prefix("Process:")).unwrap_or_default().trim();
        // An app can have processes like `com.example:sync`.
        if package.is_some_and(|p| process.split(':').next() != Some(p)) {
            return None;
        }
        let report: Vec<&str> = body.lines().take(LINES).collect();
        Some(json!({"time": format!("{day} {time}"), "kind": kind, "process": process, "report": report.join("\n")}))
    });
    reports.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0">
        <node text="" resource-id="" class="android.widget.FrameLayout" content-desc="" enabled="true" bounds="[0,0][1080,2400]">
        <node text="Send" resource-id="a.b:id/send" class="android.widget.Button" content-desc="" clickable="true" enabled="false" bounds="[100,200][300,260]"/>
        <node text="Send later &amp; more" resource-id="" class="android.widget.TextView" content-desc="" enabled="true" bounds="[0,300][300,360]"/>
        <node text="Off" resource-id="" class="x.Y" content-desc="" enabled="true" bounds="[0,0][0,0]"/>
        </node></hierarchy>"#;

    #[test]
    fn reads_and_finds_elements() {
        let all = read(XML).unwrap();
        assert_eq!(all.len(), 2, "no empty frames and nothing without a size");
        assert_eq!((all[0].centre(), &all[0].states[..]), ([200, 230], &["clickable", "disabled"][..]));
        let wanted = |text: Option<&str>, id: Option<&str>| Wanted {
            text: text.map(Into::into),
            id: id.map(Into::into),
            description: None,
        };
        let find = |text, id| wanted(text, id).find(&all).into_iter().map(|e| e.text.as_str()).collect::<Vec<_>>();
        assert_eq!(find(Some("Send"), None), ["Send"], "the exact text wins");
        assert_eq!(find(Some("send"), None), ["Send", "Send later & more"]);
        assert_eq!(find(None, Some("send")), ["Send"]);
        assert_eq!(find(None, Some("a.b:id/send")), ["Send"]);
        assert!(find(Some("later"), Some("send")).is_empty());
        assert!(wanted(None, None).check().is_err() && wanted(Some(" "), None).check().is_err());
        assert!(wanted(None, Some("send")).check().is_ok());
    }

    #[test]
    fn reads_crashes_of_one_app() {
        let line = "========================================";
        let dump = format!(
            "Drop box contents: 3 entries\n\n{line}\n2026-12-27 10:00:00 data_app_crash (text, 90 bytes)\n\
             Process: com.a:sync\nPID: 5\n\njava.lang.RuntimeException: no\n\n{line}\n\
             2026-12-27 10:01:00 system_server_wtf (text, 9 bytes)\nProcess: com.a\n\n{line}\n\
             2026-12-27 10:02:00 data_app_anr (compressed text, 9 bytes)\nProcess: com.b\nSubject: slow\n"
        );
        let all = read_crashes(&dump, None);
        assert_eq!(all.len(), 2);
        assert_eq!((&all[0]["kind"], &all[1]["kind"]), (&json!("crash"), &json!("not answering")));
        let one = read_crashes(&dump, Some("com.a"));
        assert!(one.len() == 1 && one[0]["report"].as_str().unwrap().contains("RuntimeException"));
    }
}
