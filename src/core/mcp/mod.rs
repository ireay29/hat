pub(crate) mod diagnostics;
mod json;
mod probe;

use super::{
    Runtime,
    error::{Error, Result},
    store,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use toml_edit::{DocumentMut, Item, Table};

pub type Pins = BTreeMap<String, String>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ownership {
    pub entries: BTreeMap<String, BTreeMap<String, String>>,
    pub created_file: bool,
    pub created_group: bool,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

#[derive(Deserialize)]
#[serde(tag = "transport", rename_all = "lowercase")]
pub enum Definition {
    Stdio(StdioDefinition),
    Http(HttpDefinition),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioDefinition {
    #[serde(default)]
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    pub(super) env_vars: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpDefinition {
    #[serde(default)]
    name: String,
    url: String,
}

impl Definition {
    pub fn parse(path: &str, bytes: &[u8]) -> Result<Self> {
        let mut def: Self = yaml_serde::from_slice(bytes).map_err(|_| {
            Error::invalid(format!("{path}: expected a stdio MCP definition with command or an http MCP definition with url"))
        })?;
        let name = match &mut def {
            Self::Stdio(stdio) => {
                if stdio.command.trim().is_empty() {
                    return Err(Error::invalid(format!("{path}: empty MCP command")));
                }
                let mut names = BTreeSet::new();
                for name in &stdio.env_vars {
                    if name.is_empty()
                        || name.starts_with(|c: char| c.is_ascii_digit())
                        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        || !names.insert(name)
                    {
                        return Err(Error::invalid(format!(
                            "{path}: env_vars must contain unique environment variable names"
                        )));
                    }
                }
                &mut stdio.name
            }
            Self::Http(http) => {
                // Reject URLs the browser-style parser would silently repair, as well as userinfo.
                let violation = std::cell::Cell::new(false);
                let url = url::Url::options()
                    .syntax_violation_callback(Some(&|_| violation.set(true)))
                    .parse(&http.url);
                if violation.get()
                    || !url.is_ok_and(|u| {
                        matches!(u.scheme(), "http" | "https")
                            && u.has_host()
                            && u.fragment().is_none()
                    })
                {
                    return Err(Error::invalid(format!(
                        "{path}: expected an absolute HTTP or HTTPS URL without credentials or a fragment"
                    )));
                }
                &mut http.name
            }
        };
        if name.is_empty() {
            *name = Path::new(path)
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
        }
        if !valid_name(name) {
            return Err(Error::invalid(format!("{path}: invalid MCP server name")));
        }
        Ok(def)
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Stdio(def) => &def.name,
            Self::Http(def) => &def.name,
        }
    }

    pub fn stdio(&self) -> Option<&StdioDefinition> {
        match self {
            Self::Stdio(def) => Some(def),
            Self::Http(_) => None,
        }
    }

    pub fn render_v1(&self, runtime: Runtime) -> Value {
        match self {
            Self::Stdio(def) => def.render(runtime),
            Self::Http(def) => match runtime {
                Runtime::ClaudeCode => json!({"type":"http", "url":def.url}),
                Runtime::Codex => json!({"url":def.url}),
            },
        }
    }
}

impl StdioDefinition {
    fn render(&self, runtime: Runtime) -> Value {
        let mut value = json!({"command":self.command,"args":self.args});
        match runtime {
            Runtime::ClaudeCode => {
                value["type"] = json!("stdio");
                if !self.env_vars.is_empty() {
                    value["env"] = json!(
                        self.env_vars
                            .iter()
                            .map(|n| (n, format!("${{{}}}", n)))
                            .collect::<BTreeMap<_, _>>()
                    );
                }
            }
            Runtime::Codex => {
                if !self.env_vars.is_empty() {
                    value["env_vars"] = json!(self.env_vars);
                }
            }
        }
        value
    }
}

impl Runtime {
    pub fn mcp_path(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".mcp.json",
            Self::Codex => ".codex/config.toml",
        }
    }
    pub fn mcp_group(self) -> &'static str {
        match self {
            Self::ClaudeCode => "mcpServers",
            Self::Codex => "mcp_servers",
        }
    }
}

enum Document {
    Json(String),
    Toml(DocumentMut),
}

impl Document {
    fn parse(runtime: Runtime, bytes: Option<&[u8]>) -> Result<Self> {
        let text = std::str::from_utf8(bytes.unwrap_or_default())
            .map_err(|_| Error::conflict("expected UTF-8 MCP configuration"))?;
        match runtime {
            Runtime::ClaudeCode => {
                let text = if bytes.is_none() { "{}\n" } else { text };
                if let Some(group) = json::get(text, "mcpServers")? {
                    json::empty(group)?;
                }
                Ok(Self::Json(text.to_owned()))
            }
            Runtime::Codex => {
                let doc = text
                    .parse::<DocumentMut>()
                    .map_err(|_| Error::conflict("invalid TOML configuration"))?;
                if doc.get("mcp_servers").is_some_and(|v| !v.is_table_like()) {
                    return Err(Error::conflict("mcp_servers must be a table"));
                }
                Ok(Self::Toml(doc))
            }
        }
    }

    fn has_group(&self) -> Result<bool> {
        match self {
            Self::Json(s) => Ok(json::get(s, "mcpServers")?.is_some()),
            Self::Toml(doc) => Ok(doc.contains_key("mcp_servers")),
        }
    }
    fn entry(&self, name: &str) -> Result<Option<Value>> {
        match self {
            Self::Json(s) => {
                let Some(group) = json::get(s, "mcpServers")? else {
                    return Ok(None);
                };
                json::get(group, name)?
                    .map(|v| {
                        // A duplicate field must not hide an edit that removal would discard.
                        if v.starts_with('{')
                            && let Some(env) = json::get(v, "env")?
                            && env.starts_with('{')
                        {
                            json::empty(env)?;
                        }
                        serde_json::from_str(v).map_err(|_| {
                            Error::conflict(format!("invalid mcpServers.{name} entry"))
                        })
                    })
                    .transpose()
            }
            Self::Toml(doc) => {
                let Some(item) = doc
                    .get("mcp_servers")
                    .and_then(Item::as_table_like)
                    .and_then(|t| t.get(name))
                else {
                    return Ok(None);
                };
                let table = item
                    .clone()
                    .into_table()
                    .map_err(|_| Error::conflict(format!("mcp_servers.{name} is not a table")))?;
                toml_edit::de::from_document(DocumentMut::from(table))
                    .map(Some)
                    .map_err(|_| Error::conflict(format!("cannot read mcp_servers.{name}")))
            }
        }
    }
    fn set(&mut self, name: &str, value: Option<&Value>) -> Result<()> {
        match self {
            Self::Json(text) => {
                let mut group = json::get(text, "mcpServers")?.unwrap_or("{}").to_owned();
                let rendered = value.map(serde_json::to_string).transpose()?;
                json::set(&mut group, name, rendered.as_deref())?;
                json::set(text, "mcpServers", Some(&group))
            }
            Self::Toml(doc) => {
                let item = doc.entry("mcp_servers").or_insert_with(|| {
                    let mut t = Table::new();
                    t.set_implicit(true);
                    Item::Table(t)
                });
                let group = item.as_table_like_mut().expect("validated table");
                if let Some(value) = value {
                    let table = toml_edit::ser::to_document(value)
                        .map_err(|_| Error::invalid("cannot render MCP definition"))?;
                    group.insert(name, Item::Table(table.into_table()));
                } else {
                    group.remove(name);
                }
                Ok(())
            }
        }
    }
    fn remove_empty_group(&mut self) -> Result<()> {
        match self {
            Self::Json(s) => {
                if let Some(g) = json::get(s, "mcpServers")?
                    && json::empty(g)?
                {
                    json::set(s, "mcpServers", None)?;
                }
            }
            Self::Toml(doc) => {
                if doc
                    .get("mcp_servers")
                    .and_then(Item::as_table_like)
                    .is_some_and(|t| t.is_empty())
                {
                    doc.remove("mcp_servers");
                }
            }
        }
        Ok(())
    }
    fn finish(self, may_delete: bool) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Json(s) => Ok((!may_delete || !json::empty(&s)?).then(|| s.into_bytes())),
            Self::Toml(doc) => {
                let text = doc.to_string();
                Ok((!may_delete || !text.trim().is_empty()).then(|| text.into_bytes()))
            }
        }
    }
}

fn field_hashes(value: &Value) -> Result<BTreeMap<String, String>> {
    value
        .as_object()
        .ok_or_else(|| Error::conflict("expected a server configuration object"))?
        .iter()
        .map(|(field, value)| Ok((field.clone(), store::digest(&serde_json::to_vec(value)?))))
        .collect()
}

impl Ownership {
    fn check(&self, runtime: Runtime, doc: &Document) -> Result<()> {
        for (name, expected) in &self.entries {
            let path = format!("{}.{name}", runtime.mcp_group());
            let value = doc
                .entry(name)?
                .ok_or_else(|| Error::conflict(format!("{path} is missing")))?;
            let actual = field_hashes(&value)
                .map_err(|_| Error::conflict(format!("{path} is no longer a server object")))?;
            for field in expected.keys().chain(actual.keys()) {
                if expected.get(field) != actual.get(field) {
                    return Err(Error::conflict(format!(
                        "{path}.{field} was added, removed or edited"
                    )));
                }
            }
        }
        Ok(())
    }
    pub(super) fn verify_pins(
        &self,
        store: &store::Store,
        hats: &[super::catalog::HatVersion],
        runtime: Runtime,
        renderer: super::Renderer,
    ) -> Result<()> {
        let mut entries = BTreeMap::new();
        for hat in hats {
            for (path, hash) in &hat.mcp {
                let server = Definition::parse(
                    path,
                    &store::blob(&store.conn, hash).map_err(|e| hat.material_error(path, e))?,
                )
                .map_err(|e| Error::new(5, e.message))?;
                let fields = field_hashes(&renderer.mcp(&server, runtime))?;
                if entries.insert(server.name().to_owned(), fields).is_some() {
                    return Err(Error::new(5, "duplicate MCP server in selected hats"));
                }
            }
        }
        if self.entries != entries {
            return Err(Error::new(
                5,
                format!(
                    "ownership of {} disagrees with the selected hats",
                    runtime.mcp_path()
                ),
            ));
        }
        Ok(())
    }

    pub fn values(&self, runtime: Runtime, bytes: &[u8]) -> Result<BTreeMap<String, Value>> {
        let doc = Document::parse(runtime, Some(bytes))?;
        self.check(runtime, &doc)?;
        self.entries
            .keys()
            .map(|name| Ok((name.clone(), doc.entry(name)?.expect("verified entry"))))
            .collect()
    }
    pub fn matches(&self, runtime: Runtime, bytes: &[u8]) -> bool {
        Document::parse(runtime, Some(bytes))
            .and_then(|doc| self.check(runtime, &doc))
            .is_ok()
    }
}

pub(super) fn placed_config(
    project: &super::plan::Project,
    selection: &super::plan::Selection,
    placement: &super::plan::Placement,
) -> std::io::Result<Option<super::fsops::Entry>> {
    use super::plan::{base_name, parent_dir};
    if project.id != selection.root {
        return Err(std::io::Error::other("project directory identity changed"));
    }
    let parent = parent_dir(&placement.path);
    let id = selection
        .parents
        .get(parent)
        .ok_or_else(|| std::io::Error::other("missing MCP parent directory identity"))?;
    project
        .checked_dir(parent, *id)?
        .entry(std::path::Path::new(base_name(&placement.path)))
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Change {
    pub name: String,
    pub action: &'static str,
}

pub struct Merge {
    pub bytes: Option<Vec<u8>>,
    pub ownership: Ownership,
    pub changes: Vec<Change>,
}

pub fn merge(
    runtime: Runtime,
    current: Option<&[u8]>,
    old: Option<&Ownership>,
    wanted: &BTreeMap<String, Value>,
) -> Result<Merge> {
    let mut doc = Document::parse(runtime, current)?;
    if let Some(old) = old {
        old.check(runtime, &doc)?;
    }
    let created_group = old.map_or(!doc.has_group()?, |o| o.created_group);
    let created_file = old.map_or(current.is_none(), |o| o.created_file);
    let mut entries = BTreeMap::new();
    let mut changes = Vec::new();
    if let Some(old) = old {
        for name in old.entries.keys().filter(|n| !wanted.contains_key(*n)) {
            doc.set(name, None)?;
            changes.push(Change {
                name: name.clone(),
                action: "remove",
            });
        }
    }
    for (name, value) in wanted {
        let fields = field_hashes(value)?;
        let action = match old.and_then(|o| o.entries.get(name)) {
            Some(previous) if previous == &fields => "keep",
            Some(_) => "replace",
            None if doc.entry(name)?.is_some() => {
                return Err(Error::conflict(format!(
                    "unmanaged entry occupies {}.{}",
                    runtime.mcp_group(),
                    name
                )));
            }
            None => "add",
        };
        if action != "keep" {
            doc.set(name, Some(value))?;
        }
        changes.push(Change {
            name: name.clone(),
            action,
        });
        entries.insert(name.clone(), fields);
    }
    if created_group && wanted.is_empty() {
        doc.remove_empty_group()?;
    }
    let bytes = if changes.iter().all(|c| c.action == "keep") {
        current.map(<[u8]>::to_vec)
    } else {
        doc.finish(created_file && wanted.is_empty())?
    };
    Ok(Merge {
        bytes,
        ownership: Ownership {
            entries,
            created_file,
            created_group,
        },
        changes,
    })
}
