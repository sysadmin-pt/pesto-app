use serde_json::{Map, Number, Value};
use yaml_rust2::{
    parser::{Event, MarkedEventReceiver, Parser},
    scanner::{Marker, TScalarStyle},
    Yaml, YamlLoader,
};

/// Flags aliases (`*name`) before any document is built: the loader expands them by
/// copying, so a few lines of YAML could otherwise allocate gigabytes.
struct AliasScan(bool);
impl MarkedEventReceiver for AliasScan {
    fn on_event(&mut self, event: Event, _: Marker) {
        self.0 |= matches!(event, Event::Alias(_));
    }
}

/// Parses a manifest (JSON or YAML, first document) into a JSON value for display.
/// Pure Rust: nothing is evaluated, tags are ignored, and aliases are rejected
/// so a hostile document cannot expand exponentially.
/// Largest manifest the visual view will parse.
const MAX_BYTES: usize = 2 * 1024 * 1024;

pub fn parse(text: &str) -> Result<Value, String> {
    parse_documents(text)?
        .into_iter()
        .next()
        .ok_or_else(|| "The manifest is empty.".into())
}

/// Whether the YAML uses aliases (`*name`), which loading and re-saving would expand.
pub fn has_alias(text: &str) -> Result<bool, String> {
    let mut scan = AliasScan(false);
    Parser::new_from_str(text)
        .load(&mut scan, true)
        .map_err(|e| e.to_string())?;
    Ok(scan.0)
}

/// Every document in a manifest, used to show which namespaces an apply will touch.
pub fn parse_documents(text: &str) -> Result<Vec<Value>, String> {
    if text.len() > MAX_BYTES {
        return Err("The manifest is too large for the visual view (limit 2 MiB).".into());
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Ok(vec![value]);
    }
    if has_alias(text)? {
        return Err("YAML aliases are not supported in the visual view.".into());
    }
    let documents = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
    if documents.is_empty() {
        return Err("The manifest is empty.".into());
    }
    documents.iter().map(to_json).collect()
}

/// One line per document naming its kind, name and effective namespace, for the
/// confirmation before an apply. Unlike [`parse_documents`] this has no size limit and
/// accepts aliases, as kubectl does: it reads the parser's events and keeps only
/// `kind`, `metadata.name` and `metadata.namespace`, so nothing is expanded or built.
pub fn targets(text: &str) -> Result<Vec<String>, String> {
    let docs = if let Ok(value) = serde_json::from_str::<Value>(text) {
        let field = |v: &Value| v.as_str().map(str::to_owned);
        Vec::from_iter(value.is_object().then(|| Target {
            kind: field(&value["kind"]),
            name: field(&value["metadata"]["name"]),
            namespace: field(&value["metadata"]["namespace"]),
        }))
    } else {
        let mut scan = TargetScan::default();
        Parser::new_from_str(text)
            .load(&mut scan, true)
            .map_err(|e| e.to_string())?;
        scan.docs.into_iter().flatten().collect::<Vec<_>>()
    };
    Ok(docs
        .iter()
        .map(|t| {
            let kind = t.kind.as_deref().unwrap_or("resource");
            let name = t.name.as_deref().unwrap_or("(unnamed)");
            let namespace = t.namespace.as_deref().unwrap_or("(context default)");
            format!("{kind}/{name} in {namespace}")
        })
        .collect())
}

#[derive(Default)]
struct Target {
    kind: Option<String>,
    name: Option<String>,
    namespace: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Root,
    Metadata,
    Other,
}

/// An open mapping or sequence. In a mapping, `at_key` says whether the next node is a key.
struct Frame {
    is_map: bool,
    at_key: bool,
    key: Option<String>,
    role: Role,
}

/// Collects [`Target`]s from parser events. `docs` holds `None` for a document whose root
/// is not a mapping; `anchors` remembers anchored scalars so `kind: *k` still resolves.
#[derive(Default)]
struct TargetScan {
    docs: Vec<Option<Target>>,
    stack: Vec<Frame>,
    anchors: std::collections::HashMap<usize, String>,
}

impl TargetScan {
    fn node(&mut self, value: Option<String>) {
        let Some(top) = self.stack.last_mut().filter(|f| f.is_map) else {
            return;
        };
        if top.at_key {
            top.key = value;
            top.at_key = false;
            return;
        }
        top.at_key = true;
        let Some(Some(doc)) = self.docs.last_mut() else {
            return;
        };
        let slot = match (top.role, top.key.as_deref()) {
            (Role::Root, Some("kind")) => &mut doc.kind,
            (Role::Metadata, Some("name")) => &mut doc.name,
            (Role::Metadata, Some("namespace")) => &mut doc.namespace,
            _ => return,
        };
        *slot = value;
    }
    fn open(&mut self, is_map: bool) {
        let role = match self.stack.last() {
            None => {
                if let (true, Some(doc)) = (is_map, self.docs.last_mut()) {
                    *doc = Some(Target::default());
                }
                Role::Root
            }
            Some(parent)
                if self.stack.len() == 1
                    && parent.is_map
                    && !parent.at_key
                    && parent.key.as_deref() == Some("metadata") =>
            {
                Role::Metadata
            }
            Some(_) => Role::Other,
        };
        self.stack.push(Frame {
            is_map,
            at_key: true,
            key: None,
            role,
        });
    }
    fn close(&mut self) {
        self.stack.pop();
        // A whole collection was a key (no usable name) or a value.
        if let Some(top) = self.stack.last_mut().filter(|f| f.is_map) {
            if top.at_key {
                top.key = None;
            }
            top.at_key = !top.at_key;
        }
    }
}

impl MarkedEventReceiver for TargetScan {
    fn on_event(&mut self, event: Event, _: Marker) {
        match event {
            Event::DocumentStart => {
                self.docs.push(None);
                self.stack.clear();
            }
            Event::Scalar(value, style, anchor, _) => {
                if anchor > 0 {
                    self.anchors.insert(anchor, value.clone());
                }
                let null = style == TScalarStyle::Plain
                    && matches!(value.as_str(), "~" | "null" | "Null" | "NULL");
                self.node((!null && !value.is_empty()).then_some(value));
            }
            Event::Alias(id) => {
                let value = self.anchors.get(&id).cloned();
                self.node(value);
            }
            Event::MappingStart(..) => self.open(true),
            Event::SequenceStart(..) => self.open(false),
            Event::MappingEnd | Event::SequenceEnd => self.close(),
            _ => {}
        }
    }
}

fn to_json(yaml: &Yaml) -> Result<Value, String> {
    Ok(match yaml {
        Yaml::Null => Value::Null,
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Integer(i) => Value::from(*i),
        Yaml::Real(s) => s
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(s.clone())),
        Yaml::String(s) => Value::String(s.clone()),
        Yaml::Array(items) => Value::Array(items.iter().map(to_json).collect::<Result<_, _>>()?),
        Yaml::Hash(entries) => {
            let mut map = Map::new();
            for (key, value) in entries {
                let key = match key {
                    Yaml::String(s) => s.clone(),
                    Yaml::Integer(i) => i.to_string(),
                    Yaml::Boolean(b) => b.to_string(),
                    _ => return Err("Only text keys are supported.".into()),
                };
                map.insert(key, to_json(value)?);
            }
            Value::Object(map)
        }
        Yaml::Alias(_) => return Err("YAML aliases are not supported in the visual view.".into()),
        Yaml::BadValue => return Err("The manifest contains an invalid value.".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_nested_yaml_and_rejects_invalid_input() {
        let v = parse("metadata:\n  name: sample\nspec:\n  containers:\n    - name: web\n      ports: [80, 443]\n").unwrap();
        assert_eq!(v["spec"]["containers"][0]["ports"][1], 443);
        assert!(parse("spec: [broken").is_err());
        assert!(parse(&"a: 1\n".repeat(500_000)).is_err());
        assert!(parse("a: &x [1]\nb: *x\n").is_err());
        // Tags are never evaluated; they are simply ignored.
        assert!(parse("--- !ruby/object:Object {}").unwrap().is_object());
    }
    #[test]
    fn targets_names_each_document_and_namespace() {
        let list = targets(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\n  namespace: web\n---\napiVersion: v1\nkind: Service\nmetadata:\n  name: b\n",
        )
        .unwrap();
        assert_eq!(
            list,
            ["ConfigMap/a in web", "Service/b in (context default)"]
        );
        assert!(targets("spec: [broken").is_err());
    }
    #[test]
    fn targets_accept_aliases_and_large_manifests_like_kubectl() {
        let list = targets(
            "base: &labels {app: web}\nkind: &k Deployment\nmetadata:\n  labels: *labels\n  name: api\n  annotations: {a: *k}\nspec: {template: {metadata: {name: inner, namespace: wrong}}}\n---\nkind: &k Service\nmetadata: {name: b, namespace: ~, labels: {k: *k}}\n---\n- not\n- a resource\n",
        )
        .unwrap();
        assert_eq!(
            list,
            [
                "Deployment/api in (context default)",
                "Service/b in (context default)"
            ]
        );
        let mut big = String::from(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: big\n  namespace: ops\ndata:\n",
        );
        while big.len() <= 3 * 1024 * 1024 {
            big.push_str(&format!("  k{}: value\n", big.len()));
        }
        assert_eq!(targets(&big).unwrap(), ["ConfigMap/big in ops"]);
        assert_eq!(
            targets(r#"{"kind":"Pod","metadata":{"name":"p","namespace":"x"}}"#).unwrap(),
            ["Pod/p in x"]
        );
    }
}
