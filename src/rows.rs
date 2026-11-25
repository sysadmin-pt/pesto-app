//! A listed resource with the display fields worked out once, at load time.
use crate::backend;
use serde_json::Value;

/// A column the resource table can be ordered by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Name,
    Namespace,
    Status,
    Node,
    Age,
    Details,
}

pub struct Row {
    pub value: Value,
    pub name: String,
    pub namespace: String,
    pub status: String,
    /// Whether `status` means all is well; worked out once so drawing stays cheap.
    pub healthy: bool,
    pub extra: String,
    /// Node a pod is scheduled on; empty for other resources and unscheduled pods.
    pub node: String,
    /// Creation time in Unix seconds; `None` for Helm releases, which carry no such field.
    pub created: Option<u64>,
    /// Lowercased text the search box matches against. Secret payloads never enter it.
    haystack: String,
}
impl Row {
    pub fn new(value: Value, helm: bool) -> Self {
        let text = |a: &Value, b: &Value| a.as_str().or(b.as_str()).unwrap_or("").to_owned();
        let name = text(&value["metadata"]["name"], &value["name"]);
        let namespace = text(&value["metadata"]["namespace"], &value["namespace"]);
        let status = if helm {
            value["status"].as_str().unwrap_or("unknown").to_owned()
        } else {
            backend::status(&value)
        };
        let extra = if helm {
            value["chart"].as_str().unwrap_or("").to_owned()
        } else if let Some(items) = value
            .pointer("/status/containerStatuses")
            .and_then(Value::as_array)
        {
            format!(
                "{} / {} ready",
                items.iter().filter(|x| x["ready"] == true).count(),
                items.len()
            )
        } else {
            value["kind"].as_str().unwrap_or("").to_owned()
        };
        let node = value["spec"]["nodeName"].as_str().unwrap_or("").to_owned();
        let created = value["metadata"]["creationTimestamp"]
            .as_str()
            .and_then(backend::parse_utc);
        let labels = value["metadata"]["labels"]
            .as_object()
            .map(|l| {
                l.iter()
                    .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let haystack =
            format!("{name} {namespace} {status} {extra} {node} {labels}").to_lowercase();
        Self {
            value,
            name,
            namespace,
            healthy: backend::is_healthy(&status),
            status,
            extra,
            node,
            created,
            haystack,
        }
    }
    /// Lowercased text for ordering by `key`.
    pub fn sort_text(&self, key: SortKey) -> String {
        match key {
            SortKey::Name => &self.name,
            SortKey::Namespace => &self.namespace,
            SortKey::Status => &self.status,
            SortKey::Node => &self.node,
            SortKey::Details => &self.extra,
            // Youngest first when ascending; rows without a time sort last.
            SortKey::Age => return format!("{:020}", u64::MAX - self.created.unwrap_or(0)),
        }
        .to_lowercase()
    }
    pub fn matches(&self, lowercase_query: &str) -> bool {
        self.haystack.contains(lowercase_query)
    }
}

/// Compact age as kubectl shows it: `45s`, `7m`, `3h12m`, `2d4h`.
pub fn age(seconds: u64) -> String {
    let (d, h, m) = (seconds / 86400, seconds % 86400 / 3600, seconds % 3600 / 60);
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{m}m"),
        3600..=86399 if m == 0 => format!("{h}h"),
        3600..=86399 => format!("{h}h{m}m"),
        _ if h == 0 => format!("{d}d"),
        _ => format!("{d}d{h}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secret_data_is_not_searchable() {
        let row = Row::new(
            serde_json::json!({"kind":"Secret","metadata":{"name":"db","namespace":"p","labels":{"app":"x"}},"data":{"pw":"hunter2"}}),
            false,
        );
        assert!(row.matches("db") && row.matches("app=x"));
        assert!(!row.matches("hunter2"));
    }
    #[test]
    fn age_is_compact_and_youngest_sorts_first() {
        assert_eq!(age(45), "45s");
        assert_eq!(age(420), "7m");
        assert_eq!(age(3600), "1h");
        assert_eq!(age(3 * 3600 + 12 * 60), "3h12m");
        assert_eq!(age(2 * 86400), "2d");
        assert_eq!(age(2 * 86400 + 4 * 3600 + 59), "2d4h");
        let at = |t: &str| {
            Row::new(
                serde_json::json!({"metadata":{"name":"a","creationTimestamp":t}}),
                false,
            )
        };
        let (old, new) = (at("2024-01-01T00:00:00Z"), at("2025-01-01T00:00:00Z"));
        assert!(new.sort_text(SortKey::Age) < old.sort_text(SortKey::Age));
        let none = Row::new(serde_json::json!({"metadata":{"name":"a"}}), true);
        assert_eq!(none.created, None);
        assert!(old.sort_text(SortKey::Age) < none.sort_text(SortKey::Age));
    }
    #[test]
    fn pods_know_their_node_and_it_is_searchable() {
        let pod = Row::new(
            serde_json::json!({"kind":"Pod","metadata":{"name":"a"},"spec":{"nodeName":"ip-10-0-1-5"}}),
            false,
        );
        assert_eq!(pod.node, "ip-10-0-1-5");
        assert!(pod.matches("ip-10-0-1-5"));
        assert!(
            Row::new(serde_json::json!({"metadata":{"name":"a"}}), false)
                .node
                .is_empty()
        );
    }
}
