//! Google's public list of emulator builds and Android system images.

use anyhow::{Context, Result, anyhow};
use roxmltree::{Document, Node};
use std::collections::HashMap;

const BASE: &str = "https://dl.google.com/android/repository/";
const IMAGE_LISTS: [&str; 2] = ["google_apis_playstore", "google_apis"];

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    /// Google's id, for example `system-images;android-37.2;google_apis_playstore;x86_64`.
    pub id: String,
    pub api: String,
    pub revision: Vec<u32>,
    pub size: u64,
    pub sha1: String,
    pub url: String,
    pub licence: String,
    pub play_store: bool,
    pub min_engine: Vec<u32>,
    /// Beta and canary builds, extension levels and 16 KB page size variants.
    pub special: bool,
}

impl Package {
    pub fn title(&self) -> String {
        if self.id == "emulator" {
            return format!("Emulator engine {}", dotted(&self.revision));
        }
        if self.id == "platform-tools" {
            return "Android platform tools".into();
        }
        if self.id == crate::android::ID {
            return "Google's Android CLI".into();
        }
        match android_version(&self.api) {
            Some(v) => format!("Android {v}"),
            None => format!("Android {}", self.api),
        }
    }

    pub fn detail(&self) -> String {
        let mut parts = vec![format!("API {}", self.api)];
        parts.push(if self.play_store { "Play Store" } else { "Google APIs" }.into());
        if self.id.contains("ps16k") {
            parts.push("16 KB pages".into());
        }
        parts.join(" · ")
    }
}

pub fn dotted(v: &[u32]) -> String {
    v.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
}

#[derive(Clone, Default)]
pub struct Catalog {
    pub engine: Option<Package>,
    /// Google's package with adb.
    pub tools: Option<Package>,
    /// Google's package with the Android CLI.
    pub cli: Option<Package>,
    pub images: Vec<Package>,
    pub licences: HashMap<String, String>,
}

impl Catalog {
    pub fn fetch() -> Result<Self> {
        let mut catalog = Self::default();
        let abi = if cfg!(target_arch = "aarch64") { "arm64-v8a" } else { "x86_64" };
        let mut engines = parse(&get(&format!("{BASE}repository2-3.xml"))?, BASE, &mut catalog.licences)?;
        catalog.tools = engines.iter().find(|p| p.id == "platform-tools").cloned();
        catalog.cli = engines.iter().find(|p| p.id == crate::android::ID).cloned();
        engines.retain(|p| p.id == "emulator");
        catalog.engine = engines.into_iter().max_by(|a, b| a.revision.cmp(&b.revision));
        for list in IMAGE_LISTS {
            let base = format!("{BASE}sys-img/{list}/");
            let found = parse(&get(&format!("{base}sys-img2-3.xml"))?, &base, &mut catalog.licences)?;
            catalog
                .images
                .extend(found.into_iter().filter(|p| p.id.starts_with("system-images;") && p.id.ends_with(abi)));
        }
        catalog.images = newest_first(catalog.images);
        if catalog.engine.is_none() || catalog.images.is_empty() {
            return Err(anyhow!("Google's list has no engine or no image for this computer"));
        }
        Ok(catalog)
    }

    /// The newest finished Android with the Play Store that the current engine can run.
    pub fn recommended(&self) -> Option<&Package> {
        let engine = &self.engine.as_ref()?.revision;
        self.images.iter().find(|p| p.play_store && !p.special && p.min_engine <= *engine)
    }

    pub fn find(&self, id: &str) -> Option<&Package> {
        self.engine.iter().chain(&self.cli).chain(&self.images).find(|p| p.id == id)
    }
}

fn get(url: &str) -> Result<String> {
    crate::download::agent()
        .get(url)
        .call()
        .and_then(|mut r| r.body_mut().read_to_string())
        .with_context(|| format!("Could not read {url}"))
}

/// Newest API first; one entry per id, the highest revision.
fn newest_first(mut images: Vec<Package>) -> Vec<Package> {
    images.sort_by(|a, b| {
        numbers(&b.api)
            .cmp(&numbers(&a.api))
            .then(b.play_store.cmp(&a.play_store))
            .then(a.id.cmp(&b.id))
            .then(b.revision.cmp(&a.revision))
    });
    images.dedup_by(|a, b| a.id == b.id);
    images
}

pub fn numbers(api: &str) -> Vec<u32> {
    api.split(['.', '-']).map_while(|p| p.parse().ok()).collect()
}

fn android_version(api: &str) -> Option<String> {
    let level = *numbers(api).first()?;
    Some(match level {
        21 => "5.0".into(),
        22 => "5.1".into(),
        23 => "6".into(),
        24 => "7.0".into(),
        25 => "7.1".into(),
        26 => "8.0".into(),
        27 => "8.1".into(),
        28..=31 => (level - 19).to_string(),
        32 => "12L".into(),
        33.. => (level - 20).to_string(),
        _ => return None,
    })
}

fn child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    node.children().find(|n| n.has_tag_name(name))
}

fn text<'a>(node: Node<'a, 'a>, name: &str) -> Option<&'a str> {
    child(node, name)?.text().map(str::trim)
}

fn revision(node: Option<Node>) -> Vec<u32> {
    node.into_iter()
        .flat_map(|n| n.children())
        .filter(|n| n.is_element())
        .filter_map(|n| n.text()?.trim().parse().ok())
        .collect()
}

/// Stable packages for this computer. Entries that lack a needed field are skipped.
fn parse(xml: &str, base: &str, licences: &mut HashMap<String, String>) -> Result<Vec<Package>> {
    let doc = Document::parse(xml).context("Google's list is not valid XML")?;
    for l in doc.descendants().filter(|n| n.has_tag_name("license")) {
        if let (Some(id), Some(body)) = (l.attribute("id"), l.text()) {
            licences.insert(id.into(), body.trim().into());
        }
    }
    Ok(doc.descendants().filter(|n| n.has_tag_name("remotePackage")).filter_map(|n| package(n, base)).collect())
}

fn package<'a>(node: Node<'a, 'a>, base: &str) -> Option<Package> {
    if child(node, "channelRef")?.attribute("ref") != Some("channel-0") {
        return None;
    }
    let os = match std::env::consts::OS {
        "macos" => "macosx",
        other => other,
    };
    let arch = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x64" };
    let archive = child(node, "archives")?.children().find(|a| {
        a.has_tag_name("archive")
            && text(*a, "host-os").is_none_or(|v| v == os)
            && text(*a, "host-arch").is_none_or(|v| v == arch)
    })?;
    let complete = child(archive, "complete")?;
    let id = node.attribute("path")?.to_string();
    let api = id.split(';').nth(1).unwrap_or("").trim_start_matches("android-").to_string();
    Some(Package {
        special: id.contains("ps16k") || api.contains('-') || api.chars().any(char::is_alphabetic),
        play_store: id.contains("playstore"),
        revision: revision(child(node, "revision")),
        size: text(complete, "size")?.parse().ok()?,
        sha1: text(complete, "checksum")?.to_lowercase(),
        url: format!("{base}{}", text(complete, "url")?),
        licence: child(node, "uses-license")?.attribute("ref")?.into(),
        min_engine: child(node, "dependencies")
            .and_then(|d| d.children().find(|n| n.attribute("path") == Some("emulator")))
            .map(|d| revision(child(d, "min-revision")))
            .unwrap_or_default(),
        id,
        api,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(api: &str, tag: &str, rev: u32, channel: u32, min: u32) -> String {
        format!(
            r#"<remotePackage path="system-images;android-{api};{tag};x86_64"><revision><major>{rev}</major></revision>
            <uses-license ref="l"/><dependencies><dependency path="emulator"><min-revision><major>{min}</major></min-revision></dependency></dependencies>
            <channelRef ref="channel-{channel}"/><archives><archive><complete><size>5</size><checksum type="sha1">AB</checksum><url>{api}.zip</url></complete></archive></archives></remotePackage>"#
        )
    }

    #[test]
    fn recommends_newest_finished_play_store_image_the_engine_can_run() {
        let xml = format!(
            "<r><license id=\"l\">terms</license>{}{}{}{}{}{}</r>",
            entry("36.1", "google_apis_playstore", 4, 0, 30),
            entry("37.2", "google_apis_playstore", 7, 0, 30),
            entry("37.2", "google_apis_playstore", 8, 0, 30),
            entry("38.0-beta2", "google_apis_playstore_ps16k", 1, 0, 30),
            entry("39", "google_apis_playstore", 1, 0, 99),
            entry("40", "google_apis_playstore", 1, 2, 30),
        );
        let mut licences = HashMap::new();
        let images = newest_first(parse(&xml, "http://x/", &mut licences).unwrap());
        assert_eq!(licences["l"], "terms");
        assert_eq!(images.len(), 4, "one per id, preview channel left out");
        let mut engine = images[0].clone();
        engine.revision = vec![37, 3, 10];
        let c = Catalog { engine: Some(engine), images, licences, ..Default::default() };
        let best = c.recommended().unwrap();
        assert_eq!((best.api.as_str(), best.revision[0]), ("37.2", 8));
        assert_eq!(best.title(), "Android 17");
        assert_eq!((best.url.as_str(), best.sha1.as_str()), ("http://x/37.2.zip", "ab"));
    }

    #[test]
    fn android_names() {
        for (api, name) in [("28", "9"), ("31", "12"), ("32", "12L"), ("33", "13"), ("37.2", "17")] {
            assert_eq!(android_version(api).as_deref(), Some(name));
        }
        assert_eq!(android_version("CANARY"), None);
    }
}
