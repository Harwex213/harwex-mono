//! The sections with a global value and a project override, and the values behind their fields.

use std::path::PathBuf;

use super::project::Edit;
use super::{parse_extensions, Scope, UnrealRow};
use crate::lang::{IdeConfig, LangId};

/// The sections that have a global value and a per-project override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shared {
    /// Editor › Formatting: oxfmt.
    Formatting,
    /// Languages › Language servers.
    Servers,
    /// Languages › Linters and checks.
    Linters,
}

impl Shared {
    pub const ALL: [Shared; 3] = [Shared::Formatting, Shared::Servers, Shared::Linters];

    pub fn title(self) -> &'static str {
        match self {
            Shared::Formatting => "Formatting: oxfmt",
            Shared::Servers => "Language servers",
            Shared::Linters => "Linters and checks",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    /// The `ide.toml` keys of the section.
    pub fn keys(self) -> &'static [&'static [&'static str]] {
        match self {
            Shared::Formatting => &[&["format", "oxfmt", "on_save"], &["format", "oxfmt", "extensions"]],
            Shared::Servers => &[&["languages"], &["rust", "server"], &["cpp", "clangd"], &["csharp", "server"], &["csharp", "dotnet"]],
            Shared::Linters => &[&["diagnostics", "ts"], &["diagnostics", "oxlint", "enabled"], &["diagnostics", "oxlint", "type_aware"], &["diagnostics", "eslint", "enabled"]],
        }
    }

    /// Project when the project file sets any key of the section.
    pub fn scope_in(self, own: &toml::Table) -> Scope {
        let set = |path: &[&str]| {
            let (key, tables) = path.split_last().expect("a key");
            let mut t = own;
            for name in tables {
                match t.get(*name).and_then(toml::Value::as_table) {
                    Some(inner) => t = inner,
                    None => return false,
                }
            }
            t.contains_key(*key)
        };
        if self.keys().iter().any(|k| set(k)) {
            Scope::Project
        } else {
            Scope::Global
        }
    }

    /// Copies the section's fields.
    pub fn copy(self, from: &LayerValues, to: &mut LayerValues) {
        match self {
            Shared::Formatting => {
                to.on_save = from.on_save;
                to.extensions = from.extensions.clone();
            }
            Shared::Servers => {
                to.languages = from.languages;
                to.rust_server = from.rust_server.clone();
                to.clangd = from.clangd.clone();
                to.csharp_server = from.csharp_server.clone();
                to.dotnet = from.dotnet.clone();
            }
            Shared::Linters => {
                to.ts_diagnostics = from.ts_diagnostics;
                to.oxlint = from.oxlint;
                to.oxlint_type_aware = from.oxlint_type_aware;
                to.eslint = from.eslint;
            }
        }
    }

    /// The edits from `old` to `new` for this section; `None` writes every key. `explicit` (a
    /// project override) writes values equal to the defaults too, since a missing project key
    /// means "the global value". An empty path or Auto always removes the key.
    pub fn edits(self, new: &LayerValues, old: Option<&LayerValues>, explicit: bool) -> Vec<Edit> {
        use crate::lang::config::OXFMT_DEFAULT_EXTENSIONS;
        let mut out = Vec::new();
        match self {
            Shared::Formatting => {
                if old.is_none_or(|o| o.on_save != new.on_save) {
                    out.push(if new.on_save || explicit { Edit::set(&["format", "oxfmt", "on_save"], new.on_save) } else { Edit::remove(&["format", "oxfmt", "on_save"]) });
                }
                let ext = parse_extensions(&new.extensions);
                if old.is_none_or(|o| parse_extensions(&o.extensions) != ext) {
                    let default = ext.iter().map(String::as_str).eq(OXFMT_DEFAULT_EXTENSIONS);
                    if ext.is_empty() || (default && !explicit) {
                        out.push(Edit::remove(&["format", "oxfmt", "extensions"]));
                    } else {
                        out.push(Edit::set(&["format", "oxfmt", "extensions"], ext.iter().map(String::as_str).collect::<toml_edit::Array>()));
                    }
                }
            }
            Shared::Servers => {
                if old.is_none_or(|o| o.languages != new.languages) {
                    if new.languages.iter().all(|on| *on) && !explicit {
                        out.push(Edit::remove(&["languages"]));
                    } else {
                        let keys: toml_edit::Array = LangId::ALL.iter().zip(new.languages).filter(|(_, on)| *on).map(|(l, _)| l.key()).collect();
                        out.push(Edit::set(&["languages"], keys));
                    }
                }
                let paths: [(&String, Option<&String>, &[&str]); 4] = [
                    (&new.rust_server, old.map(|o| &o.rust_server), &["rust", "server"]),
                    (&new.clangd, old.map(|o| &o.clangd), &["cpp", "clangd"]),
                    (&new.csharp_server, old.map(|o| &o.csharp_server), &["csharp", "server"]),
                    (&new.dotnet, old.map(|o| &o.dotnet), &["csharp", "dotnet"]),
                ];
                for (new, old, key) in paths {
                    if old.is_none_or(|o| o.trim() != new.trim()) {
                        out.push(Edit::path_or_remove(key, new));
                    }
                }
            }
            Shared::Linters => {
                type Flag = fn(&LayerValues) -> Option<bool>;
                let flags: [(Flag, &[&str]); 4] = [
                    (|v| v.ts_diagnostics, &["diagnostics", "ts"]),
                    (|v| v.oxlint, &["diagnostics", "oxlint", "enabled"]),
                    (|v| v.oxlint_type_aware, &["diagnostics", "oxlint", "type_aware"]),
                    (|v| v.eslint, &["diagnostics", "eslint", "enabled"]),
                ];
                for (get, key) in flags {
                    if old.map(get) != Some(get(new)) {
                        out.push(Edit::flag_or_remove(key, get(new)));
                    }
                }
            }
        }
        out
    }

    /// Removes the section's keys: the global values apply again.
    pub fn reset(self) -> Vec<Edit> {
        self.keys().iter().map(|k| Edit::remove(k)).collect()
    }
}

/// The values of the pages that write `ide.toml` keys, as the fields show them: the global
/// layer's or a project's.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerValues {
    pub on_save: bool,
    /// The file types as the user types them: comma-separated extensions.
    pub extensions: String,
    /// Per `LangId::ALL`: the server may start.
    pub languages: [bool; 4],
    pub rust_server: String,
    pub clangd: String,
    pub csharp_server: String,
    pub dotnet: String,
    pub ts_diagnostics: Option<bool>,
    pub oxlint: Option<bool>,
    pub oxlint_type_aware: Option<bool>,
    pub eslint: Option<bool>,
    pub unreal_engine: String,
    pub unreal_index_engine: bool,
    pub unreal_projects: Vec<UnrealRow>,
}

fn path_text(p: &Option<PathBuf>) -> String {
    p.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
}

impl LayerValues {
    pub fn of(config: &IdeConfig, unreal: Vec<UnrealRow>) -> LayerValues {
        let languages = LangId::ALL.map(|l| config.languages.as_ref().is_none_or(|ls| ls.contains(&l)));
        LayerValues {
            on_save: config.oxfmt.on_save,
            extensions: config.oxfmt.extensions.join(", "),
            languages,
            rust_server: path_text(&config.rust.server),
            clangd: path_text(&config.cpp.clangd),
            csharp_server: path_text(&config.csharp.server),
            dotnet: path_text(&config.csharp.dotnet),
            ts_diagnostics: config.diagnostics.ts,
            oxlint: config.diagnostics.oxlint.enabled,
            oxlint_type_aware: config.diagnostics.oxlint.type_aware,
            eslint: config.diagnostics.eslint.enabled,
            unreal_engine: path_text(&config.unreal.engine),
            unreal_index_engine: config.unreal.index_engine,
            unreal_projects: unreal,
        }
    }

    /// The edits of the project-only fields (Unreal), only keys whose value changed.
    pub fn project_edits(&self, old: &LayerValues) -> Vec<Edit> {
        let mut out = Vec::new();
        if self.unreal_engine.trim() != old.unreal_engine.trim() {
            out.push(Edit::path_or_remove(&["unreal", "engine"], &self.unreal_engine));
        }
        if self.unreal_index_engine != old.unreal_index_engine {
            out.push(if self.unreal_index_engine { Edit::set(&["unreal", "index_engine"], true) } else { Edit::remove(&["unreal", "index_engine"]) });
        }
        for row in &self.unreal_projects {
            let before = old.unreal_projects.iter().find(|r| r.rel == row.rel).map_or("", |r| r.engine.as_str());
            if row.engine.trim() != before.trim() {
                let key = crate::lang::config::project_key(&row.rel);
                out.push(Edit::path_or_remove(&["unreal", "projects", &key, "engine"], &row.engine));
            }
        }
        out
    }
}
