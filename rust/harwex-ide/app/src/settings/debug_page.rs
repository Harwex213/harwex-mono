//! Settings › Debugger: the programs with arguments that the Debug window offers
//! (`[[debug.config]]` in `.harwex/ide.toml`), and the path of `lldb-dap`.
//!
//! The file keeps what the page did not change: the comments, the order, and the entries the
//! IDE cannot read.

use egui::{pos2, vec2, RichText, Sense, TextEdit, Ui};
use toml_edit::{ArrayOfTables, InlineTable, Item, Table, Value};

use super::project::Edit;
use super::{kit, Scope, SettingsDialog};
use crate::icons::{self, Icon};
use crate::lang::config::{parse_debug_config, CONFIG_PATH};
use crate::theme::T;

/// One entry as its fields show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigDraft {
    /// The place in the file. `None` for a new one.
    index: Option<usize>,
    name: String,
    package: String,
    bin: String,
    args: String,
    env: String,
    features: String,
    /// The IDE cannot read it, so the page only removes it.
    broken: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugDraft {
    adapter: String,
    configs: Vec<ConfigDraft>,
    /// The entry with its fields on show.
    open: Option<usize>,
}

/// The new list for the file.
#[derive(Clone, Debug)]
pub struct Changes {
    old: Vec<ConfigDraft>,
    new: Vec<ConfigDraft>,
}

impl DebugDraft {
    /// `own`: the project file as read.
    pub fn of(own: &toml::Table) -> DebugDraft {
        let debug = own.get("debug").and_then(toml::Value::as_table);
        let items = debug.and_then(|d| d.get("config")).and_then(toml::Value::as_array);
        let configs = items.into_iter().flatten().enumerate().map(|(i, item)| {
            let name = item.get("name").and_then(toml::Value::as_str).unwrap_or_default().to_string();
            match parse_debug_config(item) {
                Ok(c) => ConfigDraft {
                    index: Some(i),
                    // The IDE fills in a missing name.
                    name,
                    package: c.package.unwrap_or_default(),
                    bin: c.bin,
                    args: join(&c.args),
                    env: join(&c.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>()),
                    features: c.features.join(" "),
                    broken: None,
                },
                Err(why) => ConfigDraft { index: Some(i), name, broken: Some(why), ..Default::default() },
            }
        });
        DebugDraft { adapter: debug.and_then(|d| d.get("adapter")).and_then(toml::Value::as_str).unwrap_or_default().to_string(), configs: configs.collect(), open: None }
    }

    pub fn edits(&self, old: &DebugDraft) -> Vec<Edit> {
        if self.adapter.trim() == old.adapter.trim() {
            return Vec::new();
        }
        vec![Edit::path_or_remove(&["debug", "adapter"], &self.adapter)]
    }

    pub fn changes(&self, old: &DebugDraft) -> Option<Changes> {
        (self.configs != old.configs).then(|| Changes { old: old.configs.clone(), new: self.configs.clone() })
    }

    /// Opens the first entry that cannot be saved.
    pub fn show_problem(&mut self) -> bool {
        let found = self.configs.iter().position(|c| problem(c).is_some());
        if found.is_some() {
            self.open = found;
        }
        found.is_some()
    }
}

fn problem(c: &ConfigDraft) -> Option<&'static str> {
    if c.broken.is_some() {
        return None;
    }
    if c.bin.trim().is_empty() {
        return Some("Write the name of the program.");
    }
    let (Some(_), Some(env)) = (split(&c.args), split(&c.env)) else { return Some("A quote does not end.") };
    env.iter().any(|v| v.split_once('=').is_none_or(|(k, _)| k.is_empty())).then_some("Write a variable of the environment as NAME=value.")
}

/// Words like a shell reads them: quotes and backslashes keep spaces. `None`: a quote is open.
fn split(text: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let (mut word, mut quote) = (None::<String>, None);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => word.get_or_insert_default().push(chars.next()?),
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    quote.is_none().then_some(out)
}

fn join(words: &[String]) -> String {
    let quoted = |w: &String| {
        if !w.is_empty() && !w.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\')) {
            return w.clone();
        }
        format!("\"{}\"", w.replace('\\', "\\\\").replace('"', "\\\""))
    };
    words.iter().map(quoted).collect::<Vec<_>>().join(" ")
}

/// Writes the list into the text of `ide.toml`.
pub fn apply(text: &str, changes: &Changes) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{CONFIG_PATH} is not valid TOML: {e}"))?;
    let debug = doc.as_table_mut().entry("debug").or_insert_with(|| {
        let mut t = Table::new();
        t.set_implicit(true);
        Item::Table(t)
    });
    let debug = debug.as_table_like_mut().ok_or_else(|| format!("{CONFIG_PATH}: `debug` must be a table"))?;
    let old: Vec<Table> = match debug.remove("config") {
        None => Vec::new(),
        Some(item) => item.into_array_of_tables().map_err(|_| format!("{CONFIG_PATH}: `debug.config` must be a list of tables"))?.into_iter().collect(),
    };
    if old.len() != changes.old.len() {
        return Err(format!("The configurations in {CONFIG_PATH} changed while Settings was open. Nothing is saved."));
    }
    let mut out = ArrayOfTables::new();
    for c in &changes.new {
        let mut table = c.index.and_then(|i| old.get(i)).cloned().unwrap_or_default();
        let before = c.index.and_then(|i| changes.old.get(i)).cloned().unwrap_or_default();
        if c.broken.is_none() {
            write(&mut table, c, &before);
        }
        out.push(table);
    }
    if !out.is_empty() {
        debug.insert("config", Item::ArrayOfTables(out));
    } else if debug.is_empty() {
        doc.as_table_mut().remove("debug");
    }
    Ok(doc.to_string())
}

/// Changes only the keys whose field changed.
fn write(table: &mut Table, c: &ConfigDraft, before: &ConfigDraft) {
    let list = |words: Vec<String>| (!words.is_empty()).then(|| Value::from(words.into_iter().collect::<toml_edit::Array>()));
    let text = |t: &str| Some(t.trim()).filter(|t| !t.is_empty()).map(Value::from);
    let env = || {
        let vars: InlineTable = split(&c.env)?.iter().filter_map(|v| v.split_once('=')).map(|(k, v)| (k.to_string(), Value::from(v))).collect();
        (!vars.is_empty()).then_some(Value::from(vars))
    };
    let keys: [(&str, bool, Option<Value>); 6] = [
        ("name", c.name != before.name, text(&c.name)),
        ("package", c.package != before.package, text(&c.package)),
        ("bin", c.bin != before.bin, text(&c.bin)),
        ("args", c.args != before.args, split(&c.args).and_then(list)),
        ("env", c.env != before.env, env()),
        ("features", c.features != before.features, list(c.features.split([' ', ',']).filter(|f| !f.is_empty()).map(str::to_string).collect())),
    ];
    for (key, changed, value) in keys {
        match value {
            _ if !changed => {}
            Some(v) => drop(table.insert(key, Item::Value(v))),
            None => drop(table.remove(key)),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Page

pub fn page(ui: &mut Ui, d: &mut SettingsDialog) {
    let Some(draft) = d.project.as_mut().map(|p| &mut p.debug) else {
        kit::card(ui, |ui| kit::note(ui, "Open a project to edit its run configurations."));
        return;
    };
    kit::card(ui, |ui| {
        kit::header(ui, Icon::Debug, "Run configurations", "Rust programs with arguments, for the Debug window", |ui| {
            kit::badge(ui, "Run configurations", Scope::Project);
        });
        let mut remove = None;
        for (i, c) in draft.configs.iter_mut().enumerate() {
            let open = draft.open == Some(i);
            let (toggled, removed) = title_row(ui, c, open);
            if toggled {
                draft.open = (!open).then_some(i);
            }
            if removed {
                remove = Some(i);
            }
            if open && c.broken.is_none() {
                fields(ui, c);
            }
            if let Some(why) = &c.broken {
                kit::note(ui, &format!("This entry {why}. Correct it in {CONFIG_PATH}."));
            } else if let Some(why) = problem(c).filter(|_| open) {
                ui.label(RichText::new(why).color(T.warning).size(T.font.small));
            }
            kit::divider(ui);
        }
        if let Some(i) = remove {
            draft.configs.remove(i);
            draft.open = None;
        }
        ui.add_space(6.0);
        if ui.button("Add Configuration").clicked() {
            draft.configs.push(ConfigDraft::default());
            draft.open = Some(draft.configs.len() - 1);
        }
        ui.add_space(4.0);
    });
    kit::card(ui, |ui| {
        kit::header(ui, Icon::Code, "Debugger", "The program that talks to LLDB", |ui| {
            kit::badge(ui, "Debugger", Scope::Project);
        });
        kit::path_row(ui, "lldb-dap", &mut draft.adapter, "xcrun, PATH or Homebrew LLVM", None, 0.0);
    });
}

fn title_row(ui: &mut Ui, c: &ConfigDraft, open: bool) -> (bool, bool) {
    let name = [&c.name, &c.bin].into_iter().find(|t| !t.trim().is_empty()).map_or("New configuration", |t| t.as_str());
    let mut out = (false, false);
    ui.horizontal(|ui| {
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 34.0, 30.0), Sense::click());
        crate::util::label_selectable(&r, format!("Configuration {name}"), open);
        if r.hovered() {
            ui.painter().rect_filled(rect, T.radius.row, T.hover);
        }
        let chevron = egui::Rect::from_center_size(pos2(rect.left() + 8.0, rect.center().y), egui::Vec2::splat(12.0));
        icons::paint(ui.painter(), chevron, if open { Icon::ChevronDown } else { Icon::ChevronRight }, T.tree_chevron);
        ui.painter().with_clip_rect(rect).text(pos2(rect.left() + 22.0, rect.center().y), egui::Align2::LEFT_CENTER, name, T.ui_font(), T.text);
        out.0 = r.clicked();
        out.1 = crate::layout::icon_button(ui, Icon::Close, &format!("Remove configuration {name}"), "Remove").clicked();
    });
    out
}

fn fields(ui: &mut Ui, c: &mut ConfigDraft) {
    let w = (ui.available_width() * 0.68).max(120.0);
    for (label, text, hint) in [
        ("Name", &mut c.name, "the program's name"),
        ("Program", &mut c.bin, "a binary of the package"),
        ("Package", &mut c.package, "found by the program's name"),
        ("Arguments", &mut c.args, "--port 8080 \"two words\""),
        ("Environment", &mut c.env, "RUST_LOG=debug"),
        ("Features", &mut c.features, "default features only"),
    ] {
        kit::control_row(ui, label, None, w, |ui| {
            let r = ui.add(TextEdit::singleline(text).hint_text(hint).desired_width(w).margin(vec2(6.0, 4.0)));
            crate::util::label_widget(&r, egui::WidgetType::TextEdit, format!("Configuration: {label}"));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# mine\n[debug]\nadapter = \"/dap\" # here\n\n# the server\n[[debug.config]]\nname = \"on 8080\" # shown\nbin = \"server\"\nargs = [\"--port\", \"8080\"]\n\n[[debug.config]]\nport = 1\n\n# last\n[[debug.config]]\nbin = \"tool\"\n\n[rust]\nserver = \"/ra\"\n";

    fn draft(text: &str) -> DebugDraft {
        DebugDraft::of(&text.parse().unwrap())
    }

    #[test]
    fn changes_keep_the_rest_of_the_file() {
        let old = draft(FILE);
        assert_eq!(old.configs.len(), 3);
        assert!(old.configs[1].broken.is_some());
        assert!(old.changes(&old).is_none() && old.edits(&old).is_empty());
        let mut new = old.clone();
        new.configs[0].args = "--name \"two words\"".into();
        new.configs[2].env = "A=1 B='x y'".into();
        new.configs.push(ConfigDraft { bin: "demo".into(), features: "a, b".into(), ..Default::default() });
        let text = apply(FILE, &new.changes(&old).unwrap()).unwrap();
        let want = FILE.replace("[\"--port\", \"8080\"]", "[\"--name\", \"two words\"]").replace("bin = \"tool\"\n", "bin = \"tool\"\nenv = { A = \"1\", B = \"x y\" }\n\n[[debug.config]]\nbin = \"demo\"\nfeatures = [\"a\", \"b\"]\n");
        assert_eq!(text, want);
        let config = crate::lang::IdeConfig::parse(&text);
        assert_eq!(config.debug.configs.len(), 3, "{:?}", config.warnings);
    }

    #[test]
    fn entries_go_and_come() {
        let old = draft(FILE);
        let mut new = old.clone();
        new.configs.drain(..2);
        assert_eq!(apply(FILE, &new.changes(&old).unwrap()).unwrap(), "# mine\n[debug]\nadapter = \"/dap\" # here\n\n# last\n[[debug.config]]\nbin = \"tool\"\n\n[rust]\nserver = \"/ra\"\n");
        let empty = DebugDraft::default();
        let one = DebugDraft { configs: vec![ConfigDraft { bin: "demo".into(), ..Default::default() }], ..Default::default() };
        let text = apply("", &one.changes(&empty).unwrap()).unwrap();
        assert_eq!(text, "[[debug.config]]\nbin = \"demo\"\n");
        assert_eq!(apply(&text, &empty.changes(&draft(&text)).unwrap()).unwrap(), "");
        // The file has another list now.
        assert!(apply("", &new.changes(&old).unwrap()).is_err());
        // An inline list works too.
        let inline = "debug = { config = [{ bin = \"a\" }] }\n";
        let old = draft(inline);
        let mut new = old.clone();
        new.configs[0].name = "x".into();
        let text = apply(inline, &new.changes(&old).unwrap());
        assert!(text.is_err() || crate::lang::IdeConfig::parse(text.as_ref().unwrap()).debug.configs[0].name == "x", "{text:?}");
    }

    #[test]
    fn words_of_a_shell() {
        let words = |t: &str| split(t).unwrap();
        assert_eq!(words("  a \"b c\" d'e f'g \"\" h\\ i "), ["a", "b c", "de fg", "", "h i"]);
        assert_eq!(split("a \"b"), None);
        for list in [vec!["a", "b c", "", "q\"q", "back\\slash", "it's"], vec![]] {
            let list: Vec<String> = list.into_iter().map(str::to_string).collect();
            assert_eq!(words(&join(&list)), list);
        }
    }

    #[test]
    fn what_cannot_be_saved() {
        let ok = ConfigDraft { bin: "a".into(), ..Default::default() };
        assert_eq!(problem(&ok), None);
        for bad in [ConfigDraft { bin: " ".into(), ..ok.clone() }, ConfigDraft { args: "'".into(), ..ok.clone() }, ConfigDraft { env: "A".into(), ..ok.clone() }] {
            assert!(DebugDraft { configs: vec![ok.clone(), bad], ..Default::default() }.show_problem());
        }
    }
}
