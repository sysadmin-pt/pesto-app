//! Render the JSON subset of YAML used by kubectl get. Never echo a bad response
//! into an error: the selected object may be a Secret.
use serde_json::Value;
use std::cmp::Ordering;

pub(super) fn render(text: &str) -> Result<String, String> {
    let invalid = "Invalid cluster response: expected a Kubernetes object";
    let mut object: Value = serde_json::from_str(text).map_err(|_| invalid)?;
    if !object["kind"].is_string() || !object["apiVersion"].is_string() {
        return Err(invalid.into());
    }
    let metadata = object
        .get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or(invalid)?;
    metadata.remove("managedFields");
    let mut out = String::new();
    write_value(&object, "", &mut out);
    Ok(out)
}

// kubectl sorts digit runs numerically (key2 before key10). Compare lengths and
// digits rather than parsing arbitrary annotation keys into fixed-width numbers.
fn key_order(mut a: &str, mut b: &str) -> Ordering {
    while !a.is_empty() && !b.is_empty() {
        let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
        let (i, j) = (digits(a), digits(b));
        if i > 0 && j > 0 {
            let (x, y) = (
                a[..i].trim_start_matches('0'),
                b[..j].trim_start_matches('0'),
            );
            let order = x.len().cmp(&y.len()).then(x.cmp(y)).then(i.cmp(&j));
            if order != Ordering::Equal {
                return order;
            }
            (a, b) = (&a[i..], &b[j..]);
        } else {
            let c = a.chars().next().unwrap();
            if !b.starts_with(c) {
                return a.cmp(b);
            }
            (a, b) = (&a[c.len_utf8()..], &b[c.len_utf8()..]);
        }
    }
    a.len().cmp(&b.len())
}

// Leave simple identifiers plain. JSON quotes protect YAML 1.1 booleans,
// dates, numeric-looking strings, tags and significant whitespace.
fn string(s: &str, out: &mut String) {
    if s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))
        && !matches!(
            s.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "y" | "n" | "yes" | "no" | "on" | "off"
        )
    {
        out.push_str(s);
    } else {
        let quoted = serde_json::to_string(s).expect("strings serialize to JSON");
        out.push_str(
            &quoted
                .replace('\u{85}', "\\u0085")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029"),
        );
    }
}

fn write_value(value: &Value, indent: &str, out: &mut String) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            let mut fields: Vec<_> = map.iter().collect();
            fields.sort_unstable_by(|(a, _), (b, _)| key_order(a, b));
            for (i, (key, v)) in fields.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(indent);
                }
                string(key, out);
                out.push(':');
                if v.as_object().is_some_and(|m| !m.is_empty()) {
                    out.push_str("\n  ");
                    out.push_str(indent);
                    write_value(v, &format!("{indent}  "), out);
                } else if v.as_array().is_some_and(|a| !a.is_empty()) {
                    out.push('\n');
                    out.push_str(indent);
                    write_value(v, indent, out);
                } else {
                    out.push(' ');
                    write_value(v, indent, out);
                }
            }
        }
        Value::Array(values) if !values.is_empty() => {
            for (i, v) in values.iter().enumerate() {
                if i > 0 {
                    out.push_str(indent);
                }
                out.push_str("- ");
                write_value(v, &format!("{indent}  "), out);
            }
        }
        // A literal block clips extra final newlines and infers indentation.
        // Quote strings that would lose whitespace under those rules.
        Value::String(s)
            if s.contains('\n')
                && !s.starts_with(char::is_whitespace)
                && !s.ends_with("\n\n")
                && !s.contains(|c: char| {
                    (c.is_control() && c != '\n') || matches!(c, '\u{2028}' | '\u{2029}')
                }) =>
        {
            out.push_str(if s.ends_with('\n') { "|\n" } else { "|-\n" });
            for line in s.lines() {
                out.push_str(indent);
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
        }
        Value::String(s) => {
            string(s, out);
            out.push('\n');
        }
        _ => {
            out.push_str(&value.to_string());
            out.push('\n');
        }
    }
}
