//! Built-in browser tags come from typed rows and never change the user's catalog.
use super::{BrowserItemKey, EntryKind};
use hex_engine::NativeDeviceClass;
use hex_plugin_catalog::{PluginRole, RowClass};
use std::borrow::Cow;
use std::collections::BTreeSet;

pub(super) const CONTENT_TAGS: &[&str] = &[
    "sample",
    "preset",
    "device",
    "vst3",
    "clap plug-in",
    "project",
    "package",
    "folder",
    "audio clip",
    "midi clip",
];
// Clip labels remain manual until the browser has standalone clip rows.
pub(super) const AUTOMATIC: &[&str] = CONTENT_TAGS.split_at(CONTENT_TAGS.len() - 2).0;
const ROLE_GROUP: usize = 5;

pub(super) fn file(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::WaveAudio => "sample",
        EntryKind::DevicePreset => "preset",
        EntryKind::Project => "project",
        EntryKind::DevicePackage => "package",
        EntryKind::Directory => "folder",
    }
}

pub(super) fn plugin(class: &RowClass, path: &std::path::Path) -> &'static str {
    match class {
        RowClass::Clap(_) => "clap plug-in",
        RowClass::Vst3(_) => "vst3",
        RowClass::Module
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("clap")) =>
        {
            "clap plug-in"
        }
        RowClass::Module => "vst3",
    }
}

pub(super) fn device_role(class: NativeDeviceClass) -> &'static str {
    match class {
        NativeDeviceClass::Instrument => "instrument",
        NativeDeviceClass::Effect => "audio effect",
        NativeDeviceClass::MidiProcessor => "midi effect",
    }
}

pub(super) fn plugin_role(role: PluginRole) -> &'static str {
    match role {
        PluginRole::Instrument => "instrument",
        PluginRole::Effect => "audio effect",
    }
}

impl BrowserItemKey {
    pub(super) fn content_tag(&self) -> &'static str {
        match self {
            Self::Entry(_, kind) => file(*kind),
            Self::ProjectSample(..) => "sample",
            Self::Device(..) => "device",
            Self::Plugin(path, class) => plugin(class, path),
        }
    }
}

fn inline_content(token: &str) -> Option<&'static str> {
    let (key, value) = token.split_once(':')?;
    if !key.eq_ignore_ascii_case("tag") {
        return None;
    }
    let value = if value.eq_ignore_ascii_case("clap-plugin") {
        "clap plug-in"
    } else {
        value
    };
    AUTOMATIC
        .iter()
        .copied()
        .find(|tag| tag.eq_ignore_ascii_case(value))
}

fn has_automatic_chip(content: &BTreeSet<String>) -> bool {
    content.iter().any(|tag| AUTOMATIC.contains(&tag.as_str()))
}

pub(super) fn has_content(content: &BTreeSet<String>, text: &str) -> bool {
    has_automatic_chip(content)
        || text
            .split_whitespace()
            .any(|token| inline_content(token).is_some())
}

/// Resolve the built-in choices once per query. A group satisfied by the
/// row itself needs no assigned tag. Other groups still use catalog taxonomy.
pub(super) struct Filter<'a> {
    pub text: Cow<'a, str>,
    content: &'a BTreeSet<String>,
    inline: Vec<&'static str>,
    manual: Vec<Vec<String>>,
    manual_content: bool,
    roles: &'a BTreeSet<String>,
}

impl<'a> Filter<'a> {
    pub(super) fn new(
        groups: &'a [BTreeSet<String>; super::samples::TAG_GROUP_COUNT],
        text: &'a str,
    ) -> Self {
        let content = &groups[0];
        let roles = &groups[ROLE_GROUP];
        let mut manual = Vec::new();
        let other: Vec<_> = content
            .iter()
            .filter(|s| !AUTOMATIC.contains(&s.as_str()))
            .cloned()
            .collect();
        let manual_content = !other.is_empty();
        if manual_content {
            manual.push(other);
        }
        for (index, group) in groups.iter().enumerate().skip(1) {
            if index != ROLE_GROUP && !group.is_empty() {
                manual.push(group.iter().cloned().collect());
            }
        }
        if !roles.is_empty() {
            manual.push(roles.iter().cloned().collect());
        }
        let mut inline = Vec::new();
        let mut text = Cow::Borrowed(text);
        if text.contains(':') {
            let terms: Vec<_> = text
                .split_whitespace()
                .filter(|token| {
                    if let Some(kind) = inline_content(token) {
                        inline.push(kind);
                        false
                    } else {
                        true
                    }
                })
                .collect();
            if !inline.is_empty() {
                text = Cow::Owned(terms.join(" "));
            }
        }
        Self {
            text,
            content,
            inline,
            manual,
            manual_content,
            roles,
        }
    }

    pub(super) fn groups(&self, kind: &str, role: Option<&str>) -> Option<&[Vec<String>]> {
        if self.inline.iter().any(|tag| *tag != kind) {
            return None;
        }
        let matched = self.content.contains(kind);
        if !self.content.is_empty() && !matched && !self.manual_content {
            return None;
        }
        // Manual content and roles bookend the remaining groups so matching
        // a built-in tag only narrows a slice, even in a large directory.
        let start = usize::from(matched && self.manual_content);
        let end = self.manual.len() - usize::from(role.is_some_and(|r| self.roles.contains(r)));
        Some(&self.manual[start..end])
    }

    pub(super) fn has_content(&self) -> bool {
        !self.inline.is_empty() || has_automatic_chip(self.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn clap_format_is_distinct_from_the_drum_tag_and_combines_with_role() {
        let mut groups = std::array::from_fn(|_| BTreeSet::new());
        groups[ROLE_GROUP].insert("instrument".into());
        let filter = Filter::new(&groups, "tag:clap-plugin keys");
        assert_eq!(filter.text, "keys");
        let path = Path::new("Keys.CLAP");
        for class in [RowClass::Module, RowClass::Clap("test.keys".into())] {
            let kind = plugin(&class, path);
            assert!(filter.groups(kind, Some("instrument")).unwrap().is_empty());
            assert!(!filter.groups(kind, None).unwrap().is_empty());
        }
        assert!(filter.groups("vst3", Some("instrument")).is_none());
        assert_eq!(Filter::new(&groups, "tag:clap").text, "tag:clap");
    }
}
