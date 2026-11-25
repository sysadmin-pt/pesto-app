//! Edits to the user's kubeconfig that kubectl cannot make: renaming a context together
//! with its cluster and user entries, writing the entries for an Amazon EKS cluster, and
//! finding the contexts that came from EKS.
use crate::{backend::expand_path, manifest};
use serde_json::Value;
use std::path::{Path, PathBuf};
use yaml_rust2::{Yaml, YamlEmitter, YamlLoader};

fn key(text: &str) -> Yaml {
    Yaml::String(text.to_owned())
}
fn name_of(entry: &Yaml) -> Option<&str> {
    entry["name"].as_str()
}
fn list<'a>(doc: &'a mut Yaml, section: &str) -> Option<&'a mut Vec<Yaml>> {
    doc.as_mut_hash()?.get_mut(&key(section))?.as_mut_vec()
}
fn set_field(entry: &mut Yaml, field: &str, value: &str) {
    if let Some(slot) = entry.as_mut_hash().and_then(|h| h.get_mut(&key(field))) {
        *slot = key(value);
    }
}
/// Number of contexts whose `field` (`cluster` or `user`) is `name`.
fn references(doc: &Yaml, field: &str, name: &str) -> usize {
    doc["contexts"].as_vec().map_or(0, |all| {
        all.iter()
            .filter(|c| c["context"][field].as_str() == Some(name))
            .count()
    })
}

/// Names may not be empty, start with `-` (kubectl would read it as a flag) or hold spaces.
pub fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_whitespace) {
        return Err("Names cannot be empty, start with '-' or contain spaces.".into());
    }
    Ok(())
}

/// Renames context `old` to `new` and gives its cluster and user entries the same name,
/// so nothing keeps the old name. An entry shared with another context is copied, not
/// moved, so the other context keeps working. `new == old` just re-applies the name to the
/// cluster and user entries. A different entry already called `new` is an error, except
/// an unused one when `replace_unused` is set (a fresh sync leaves the old copy behind).
/// `elsewhere` holds the other kubeconfig files kubectl merges with this one: a name
/// taken there is always an error, since kubectl would show only one of the two entries.
/// `Ok(None)` means this text has no context `old`.
pub fn rename_context(
    text: &str,
    old: &str,
    new: &str,
    replace_unused: bool,
    elsewhere: &[Yaml],
) -> Result<Option<String>, String> {
    valid_name(new)?;
    let mut doc = parse(text)?;
    let doc = &mut doc;
    let Some(index) = doc["contexts"]
        .as_vec()
        .and_then(|all| all.iter().position(|c| name_of(c) == Some(old)))
    else {
        return Ok(None);
    };
    let defines = |doc: &Yaml, section: &str| {
        doc[section]
            .as_vec()
            .is_some_and(|all| all.iter().any(|e| name_of(e) == Some(new)))
    };
    let defined_elsewhere = |section: &str| elsewhere.iter().any(|other| defines(other, section));
    if old != new && (defines(doc, "contexts") || defined_elsewhere("contexts")) {
        return Err(format!("A context named {new} already exists."));
    }
    for (section, field, kind) in [
        ("clusters", "cluster", "cluster"),
        ("users", "user", "user"),
    ] {
        let Some(current) = doc["contexts"][index]["context"][field]
            .as_str()
            .map(str::to_owned)
        else {
            continue;
        };
        if current == new {
            continue;
        }
        if defined_elsewhere(section) {
            return Err(format!("A {kind} named {new} already exists."));
        }
        if defines(doc, section) {
            if !(replace_unused && references(doc, field, new) == 0) {
                return Err(format!("A {kind} named {new} already exists."));
            }
            if let Some(all) = list(doc, section) {
                all.retain(|e| name_of(e) != Some(new));
            }
        }
        let shared = references(doc, field, &current) > 1;
        let all = list(doc, section).ok_or_else(|| format!("The kubeconfig has no {section}."))?;
        let at = all
            .iter()
            .position(|e| name_of(e) == Some(current.as_str()))
            .ok_or_else(|| format!("The context points at a {kind} that is not defined."))?;
        if shared {
            let mut copy = all[at].clone();
            set_field(&mut copy, "name", new);
            all.push(copy);
        } else {
            set_field(&mut all[at], "name", new);
        }
        set_field(
            &mut doc["contexts"].as_mut_vec().unwrap()[index]["context"],
            field,
            new,
        );
    }
    let entry = &mut doc["contexts"].as_mut_vec().unwrap()[index];
    set_field(entry, "name", new);
    if doc["current-context"].as_str() == Some(old) {
        set_field(doc, "current-context", new);
    }
    emit(doc).map(Some)
}

/// Removes context `name` and the cluster and user entries no other context uses.
/// `Ok(None)` means this text has no such context.
pub fn delete_context(text: &str, name: &str) -> Result<Option<String>, String> {
    let mut doc = parse(text)?;
    let Some(context) = doc["contexts"]
        .as_vec()
        .and_then(|all| all.iter().find(|c| name_of(c) == Some(name)).cloned())
    else {
        return Ok(None);
    };
    if let Some(all) = list(&mut doc, "contexts") {
        all.retain(|c| name_of(c) != Some(name));
    }
    for (section, field) in [("clusters", "cluster"), ("users", "user")] {
        if let Some(entry) = context["context"][field].as_str() {
            if references(&doc, field, entry) == 0 {
                if let Some(all) = list(&mut doc, section) {
                    all.retain(|e| name_of(e) != Some(entry));
                }
            }
        }
    }
    if doc["current-context"].as_str() == Some(name) {
        set_field(&mut doc, "current-context", "");
    }
    emit(&doc).map(Some)
}

/// Shown when a kubeconfig uses YAML anchors and aliases, which rewriting would break.
const ALIAS_ADVICE: &str = "This kubeconfig uses YAML aliases (&anchor and *alias), which Pesto does not rewrite because it would break them. Remove the aliases from the file, or make the change yourself with kubectl (for example `kubectl config rename-context OLD NEW`).";
/// Shown when the file being edited is fine but another file kubectl merges with it is not.
const OTHER_ALIAS_ADVICE: &str = "Another kubeconfig file in your list uses YAML aliases (&anchor and *alias), so Pesto cannot check that the new name is free there and made no change. Remove the aliases from that file, or point Settings at a single kubeconfig file, then try again.";

fn parse(text: &str) -> Result<Yaml, String> {
    if manifest::has_alias(text)? {
        return Err(ALIAS_ADVICE.into());
    }
    let mut docs = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
    match docs.as_mut_slice() {
        [doc] => Ok(std::mem::replace(doc, Yaml::Null)),
        // kubectl accepts an empty file in the list.
        [] => Ok(Yaml::Null),
        _ => Err("The kubeconfig is not a single YAML document.".into()),
    }
}
fn emit(doc: &Yaml) -> Result<String, String> {
    let mut out = String::new();
    YamlEmitter::new(&mut out)
        .dump(doc)
        .map_err(|e| e.to_string())?;
    out.push('\n');
    Ok(out)
}

/// The kubeconfig files kubectl reads: the app's setting, else `KUBECONFIG`, else the default.
pub(crate) fn files(setting: &str) -> Vec<PathBuf> {
    let joined = if setting.trim().is_empty() {
        std::env::var("KUBECONFIG").unwrap_or_default()
    } else {
        setting.to_owned()
    };
    let listed: Vec<PathBuf> = joined
        .split(':')
        .filter(|p| !p.trim().is_empty())
        .map(|p| PathBuf::from(expand_path(p)))
        .collect();
    if !listed.is_empty() {
        return listed;
    }
    std::env::var_os("HOME")
        .map(|home| vec![PathBuf::from(home).join(".kube/config")])
        .unwrap_or_default()
}

/// The kubeconfig files that exist, each once, with their text.
fn load(setting: &str) -> Result<Vec<(PathBuf, String)>, String> {
    let mut loaded: Vec<(PathBuf, String)> = Vec::new();
    for path in files(setting) {
        let Ok(path) = std::fs::canonicalize(&path) else {
            continue;
        };
        if loaded.iter().any(|(p, _)| *p == path) {
            continue;
        }
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        loaded.push((path, text));
    }
    Ok(loaded)
}
/// The texts in `loaded` other than the one at `index`.
fn others(loaded: &[(PathBuf, String)], index: usize) -> Vec<&str> {
    loaded
        .iter()
        .enumerate()
        .filter(|&(j, _)| j != index)
        .map(|(_, (_, t))| t.as_str())
        .collect()
}
/// Writes `out` over the kubeconfig at `path`. The previous file is kept next to it as
/// `<name>.pesto-bak`, and the new one replaces it in one step with the same permissions.
/// A file that does not exist yet is created readable by its owner only.
fn replace(path: &Path, out: &str) -> Result<(), String> {
    let with_suffix = |suffix: &str| {
        let mut name = path.to_path_buf().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };
    let (backup, temp) = (with_suffix(".pesto-bak"), with_suffix(".pesto-tmp"));
    let io = |e: std::io::Error| format!("{}: {e}", path.display());
    let permissions = match std::fs::metadata(path) {
        Ok(meta) => {
            std::fs::copy(path, &backup).map_err(io)?;
            meta.permissions()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            std::os::unix::fs::PermissionsExt::from_mode(0o600)
        }
        Err(e) => return Err(io(e)),
    };
    // The temp file is created with the final mode, so credentials are never readable by
    // others, even briefly; a leftover from an earlier crash is removed, not reused.
    match std::fs::remove_file(&temp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(e)),
        _ => {}
    }
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(permissions.mode() & 0o777)
            .open(&temp)
            .map_err(io)?;
        file.write_all(out.as_bytes()).map_err(io)?;
    }
    // The umask may have narrowed the mode; match the original file's exactly.
    std::fs::set_permissions(&temp, permissions).map_err(io)?;
    std::fs::rename(&temp, path).map_err(io)
}
/// Applies `edit` to the kubeconfig file whose text it accepts (returns `Some`); `edit` also
/// gets the texts of the other files. See [`replace`] for how the file is written.
fn edit_files(
    setting: &str,
    context: &str,
    edit: impl Fn(&str, &[&str]) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let loaded = load(setting)?;
    for (i, (path, text)) in loaded.iter().enumerate() {
        let Some(out) =
            edit(text, &others(&loaded, i)).map_err(|e| format!("{}: {e}", path.display()))?
        else {
            continue;
        };
        return replace(path, &out);
    }
    Err(format!(
        "Context {context} was not found in the kubeconfig file(s)."
    ))
}
/// The other kubeconfig files, parsed, to check names against.
fn parse_others(others: &[&str]) -> Result<Vec<Yaml>, String> {
    others
        .iter()
        .map(|t| match manifest::has_alias(t) {
            Ok(true) => Err(OTHER_ALIAS_ADVICE.to_owned()),
            _ => parse(t).map_err(|e| format!("Cannot check the other kubeconfig files: {e}")),
        })
        .collect()
}
/// [`rename_context`] applied to the kubeconfig file that holds `old`, refusing names
/// that any of the other files already uses.
pub fn rename_in_files(
    setting: &str,
    old: &str,
    new: &str,
    replace_unused: bool,
) -> Result<(), String> {
    edit_files(setting, old, |text, others| {
        rename_context(text, old, new, replace_unused, &parse_others(others)?)
    })
}
/// [`delete_context`] applied to the kubeconfig file that holds `name`.
pub fn delete_in_files(setting: &str, name: &str) -> Result<(), String> {
    edit_files(setting, name, |text, _| delete_context(text, name))
}

/// The kubeconfig entries for one EKS cluster, signed in through `pesto eks get-token`.
pub struct EksEntry<'a> {
    /// Name of the context, and of its cluster and user entries.
    pub context: &'a str,
    pub cluster: &'a str,
    pub region: &'a str,
    pub server: &'a str,
    pub ca_data: &'a str,
    /// Path of the Pesto executable kubectl runs for a token.
    pub command: &'a str,
}
fn mapping(pairs: Vec<(&str, Yaml)>) -> Yaml {
    Yaml::Hash(pairs.into_iter().map(|(k, v)| (key(k), v)).collect())
}
/// The `exec` block that makes kubectl ask Pesto for a token. `--cluster-name` and
/// `--region` are the flags [`eks_contexts`] recognises EKS contexts by.
fn pesto_exec(command: &str, cluster: &str, region: &str) -> Yaml {
    let args = [
        "eks",
        "get-token",
        "--cluster-name",
        cluster,
        "--region",
        region,
    ];
    mapping(vec![
        ("apiVersion", key("client.authentication.k8s.io/v1beta1")),
        ("command", key(command)),
        ("args", Yaml::Array(args.iter().map(|a| key(a)).collect())),
        ("interactiveMode", key("Never")),
    ])
}
/// `text` with the context, cluster and user entries for `entry`, all named
/// `entry.context`, made the current context as `aws eks update-kubeconfig` does. A context
/// of that name is replaced in place, and the entries only it used are removed. A cluster
/// or user of that name used by another context, or any entry of that name in one of the
/// other kubeconfig files (`elsewhere`), is an error.
pub fn write_eks_context(
    text: &str,
    entry: &EksEntry,
    elsewhere: &[Yaml],
) -> Result<String, String> {
    valid_name(entry.context)?;
    let name = entry.context;
    let mut doc = parse(text)?;
    if doc.is_null() {
        doc = mapping(vec![
            ("apiVersion", key("v1")),
            ("kind", key("Config")),
            ("preferences", mapping(Vec::new())),
        ]);
    }
    let hash = doc
        .as_mut_hash()
        .ok_or("The kubeconfig is not a YAML mapping.")?;
    for section in ["clusters", "contexts", "users"] {
        let slot = hash.entry(key(section)).or_insert(Yaml::Array(Vec::new()));
        if slot.is_null() {
            *slot = Yaml::Array(Vec::new());
        }
        if slot.as_vec().is_none() {
            return Err(format!("The kubeconfig's {section} is not a list."));
        }
    }
    let defines = |doc: &Yaml, section: &str| {
        doc[section]
            .as_vec()
            .is_some_and(|all| all.iter().any(|e| name_of(e) == Some(name)))
    };
    for (section, kind) in [
        ("contexts", "context"),
        ("clusters", "cluster"),
        ("users", "user"),
    ] {
        if elsewhere.iter().any(|other| defines(other, section)) {
            return Err(format!(
                "A {kind} named {name} already exists in another kubeconfig file."
            ));
        }
    }
    let contexts = list(&mut doc, "contexts").expect("checked above");
    let index = contexts.iter().position(|c| name_of(c) == Some(name));
    let old = index.map(|i| contexts.remove(i));
    for (section, field, kind) in [
        ("clusters", "cluster", "cluster"),
        ("users", "user", "user"),
    ] {
        // The old context's own entry, unless another context still uses it.
        if let Some(entry) = old.as_ref().and_then(|c| c["context"][field].as_str()) {
            if references(&doc, field, entry) == 0 {
                let entry = entry.to_owned();
                list(&mut doc, section)
                    .expect("checked above")
                    .retain(|e| name_of(e) != Some(entry.as_str()));
            }
        }
        if defines(&doc, section) {
            if references(&doc, field, name) > 0 {
                return Err(format!("A {kind} named {name} is used by another context."));
            }
            list(&mut doc, section)
                .expect("checked above")
                .retain(|e| name_of(e) != Some(name));
        }
    }
    list(&mut doc, "clusters")
        .expect("checked above")
        .push(mapping(vec![
            ("name", key(name)),
            (
                "cluster",
                mapping(vec![
                    ("server", key(entry.server)),
                    ("certificate-authority-data", key(entry.ca_data)),
                ]),
            ),
        ]));
    list(&mut doc, "users")
        .expect("checked above")
        .push(mapping(vec![
            ("name", key(name)),
            (
                "user",
                mapping(vec![(
                    "exec",
                    pesto_exec(entry.command, entry.cluster, entry.region),
                )]),
            ),
        ]));
    let context = mapping(vec![
        ("name", key(name)),
        (
            "context",
            mapping(vec![("cluster", key(name)), ("user", key(name))]),
        ),
    ]);
    let contexts = list(&mut doc, "contexts").expect("checked above");
    contexts.insert(index.unwrap_or(contexts.len()), context);
    doc.as_mut_hash()
        .expect("checked above")
        .insert(key("current-context"), key(name));
    emit(&doc)
}
/// [`write_eks_context`] applied to the kubeconfig file that already holds the context, else
/// to the first file kubectl reads, which is created if needed. Returns that file.
pub fn write_eks_in_files(setting: &str, entry: &EksEntry) -> Result<PathBuf, String> {
    if setting.contains(':') {
        return Err("Choose a single kubeconfig file for cloud imports".into());
    }
    let loaded = load(setting)?;
    let holds = |text: &str| {
        parse(text).is_ok_and(|doc| {
            doc["contexts"]
                .as_vec()
                .is_some_and(|all| all.iter().any(|c| name_of(c) == Some(entry.context)))
        })
    };
    let (path, text, others) = match loaded.iter().position(|(_, text)| holds(text)) {
        Some(i) => (
            loaded[i].0.clone(),
            loaded[i].1.as_str(),
            others(&loaded, i),
        ),
        None => {
            let first = files(setting)
                .into_iter()
                .next()
                .ok_or("No kubeconfig file to write to.")?;
            let first = std::fs::canonicalize(&first).unwrap_or(first);
            match loaded.iter().position(|(p, _)| *p == first) {
                Some(i) => (first, loaded[i].1.as_str(), others(&loaded, i)),
                None => (first, "", loaded.iter().map(|(_, t)| t.as_str()).collect()),
            }
        }
    };
    let out = write_eks_context(text, entry, &parse_others(&others)?)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    replace(&path, &out)?;
    Ok(path)
}

/// The flag values `--cluster-name` and `--region` in an exec plugin's arguments.
fn eks_flags(args: &[&str]) -> Option<(String, String)> {
    let flag = |name: &str| {
        let i = args.iter().position(|a| *a == name)?;
        args.get(i + 1).map(|v| (*v).to_owned())
    };
    Some((flag("--cluster-name")?, flag("--region")?))
}
/// `text` with the user of EKS context `context` asking Pesto (`command`) for tokens instead
/// of whatever it ran before (the AWS CLI, or Pesto at another path). The cluster and region
/// come from that user's current exec arguments. `Ok(None)`: this text has no such context.
pub fn use_pesto_credentials(
    text: &str,
    context: &str,
    command: &str,
) -> Result<Option<String>, String> {
    let mut doc = parse(text)?;
    let Some(user) = doc["contexts"].as_vec().and_then(|all| {
        all.iter()
            .find(|c| name_of(c) == Some(context))
            .map(|c| c["context"]["user"].as_str().unwrap_or("").to_owned())
    }) else {
        return Ok(None);
    };
    if references(&doc, "user", &user) > 1 {
        return Err(format!(
            "The user entry {user} is shared with other contexts; change it with kubectl."
        ));
    }
    let users = list(&mut doc, "users").ok_or("The kubeconfig has no users.")?;
    let entry = users
        .iter_mut()
        .find(|u| name_of(u) == Some(user.as_str()))
        .ok_or("The context points at a user that is not defined.")?;
    let args: Vec<&str> = entry["user"]["exec"]["args"]
        .as_vec()
        .map(|args| args.iter().filter_map(Yaml::as_str).collect())
        .unwrap_or_default();
    let (cluster, region) =
        eks_flags(&args).ok_or(format!("Context {context} is not an EKS context."))?;
    let exec = pesto_exec(command, &cluster, &region);
    *entry = mapping(vec![
        ("name", key(&user)),
        ("user", mapping(vec![("exec", exec)])),
    ]);
    emit(&doc).map(Some)
}
/// [`use_pesto_credentials`] applied to the kubeconfig file that holds `context`.
pub fn use_pesto_in_files(setting: &str, context: &str, command: &str) -> Result<(), String> {
    edit_files(setting, context, |text, _| {
        use_pesto_credentials(text, context, command)
    })
}
/// Each context (from `kubectl config view -o json`) whose user runs an EKS token command,
/// with that command: `aws eks get-token` or `pesto eks get-token`.
fn eks_token_commands(view: &Value) -> Vec<(String, String)> {
    let (Some(contexts), Some(users)) = (view["contexts"].as_array(), view["users"].as_array())
    else {
        return Vec::new();
    };
    contexts
        .iter()
        .filter_map(|c| {
            let user = c["context"]["user"].as_str()?;
            let exec = &users.iter().find(|u| u["name"] == user)?["user"]["exec"];
            let args: Vec<&str> = exec["args"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            let at = args.iter().position(|a| *a == "eks")?;
            (args.get(at + 1) == Some(&"get-token")).then_some(())?;
            Some((
                c["name"].as_str()?.to_owned(),
                exec["command"].as_str()?.to_owned(),
            ))
        })
        .collect()
}
/// EKS contexts whose tokens come from the AWS CLI.
pub fn aws_cli_contexts(view: &Value) -> Vec<String> {
    eks_token_commands(view)
        .into_iter()
        .filter(|(_, command)| Path::new(command).file_name().is_some_and(|n| n == "aws"))
        .map(|(context, _)| context)
        .collect()
}
/// EKS contexts whose tokens come from a Pesto executable that is gone, because the app was
/// moved or renamed: their command has the same file name as `current` but another path,
/// and nothing exists at that path any more.
pub fn moved_pesto_contexts(view: &Value, current: &Path) -> Vec<String> {
    eks_token_commands(view)
        .into_iter()
        .filter(|(_, command)| {
            let command = Path::new(command);
            command.is_absolute()
                && command != current
                && command.file_name() == current.file_name()
                && !command.exists()
        })
        .map(|(context, _)| context)
        .collect()
}

/// Contexts created for an EKS cluster, as `(region, cluster name, context, account)`. Found
/// from the `--region` and `--cluster-name` the AWS CLI or Pesto writes into the user's exec command,
/// so they are recognised however the context has been renamed since. The account comes
/// from the cluster entry while it still has the ARN name the AWS CLI gave it, else is empty.
pub fn eks_contexts(view: &Value) -> Vec<(String, String, String, String)> {
    let flag = |args: &[Value], name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let (Some(contexts), Some(users)) = (view["contexts"].as_array(), view["users"].as_array())
    else {
        return Vec::new();
    };
    contexts
        .iter()
        .filter_map(|c| {
            let user = c["context"]["user"].as_str()?;
            let exec =
                users.iter().find(|u| u["name"] == user)?["user"]["exec"]["args"].as_array()?;
            let account = c["context"]["cluster"]
                .as_str()
                .and_then(eks_arn_account)
                .unwrap_or_default();
            Some((
                flag(exec, "--region")?,
                flag(exec, "--cluster-name")?,
                c["name"].as_str()?.to_owned(),
                account,
            ))
        })
        .collect()
}
/// Account id from an EKS cluster ARN: `arn:<partition>:eks:<region>:<account>:cluster/<name>`.
fn eks_arn_account(arn: &str) -> Option<String> {
    let parts: Vec<&str> = arn.splitn(6, ':').collect();
    match parts.as_slice() {
        ["arn", _, "eks", _, account, rest]
            if rest.starts_with("cluster/") && account.chars().all(|c| c.is_ascii_digit()) =>
        {
            Some((*account).to_owned())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CONFIG: &str = "apiVersion: v1\nkind: Config\ncurrent-context: old\ncontexts:\n- name: old\n  context:\n    cluster: arn-old\n    user: arn-old\n- name: other\n  context:\n    cluster: shared\n    user: arn-old-user\n- name: third\n  context:\n    cluster: shared\n    user: u3\nclusters:\n- name: arn-old\n  cluster:\n    server: https://a\n- name: shared\n  cluster:\n    server: https://b\nusers:\n- name: arn-old\n  user:\n    exec:\n      args: [--region, eu-west-1, eks, get-token, --cluster-name, prod]\n- name: u3\n  user: {}\n- name: arn-old-user\n  user: {}\n";
    fn names(doc: &Yaml, section: &str) -> Vec<String> {
        doc[section]
            .as_vec()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_owned())
            .collect()
    }
    fn parsed(text: &str) -> Yaml {
        YamlLoader::load_from_str(text).unwrap().remove(0)
    }
    #[test]
    fn an_aliased_file_among_several_is_explained_and_nothing_changes() {
        let dir = std::env::temp_dir().join(format!("pesto-test-alias-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (main, aliased) = (dir.join("main"), dir.join("aliased"));
        std::fs::write(&main, CONFIG).unwrap();
        std::fs::write(
            &aliased,
            "base: &b {server: https://x}\nclusters:\n- name: c\n  cluster: *b\n",
        )
        .unwrap();
        let setting = format!("{}:{}", main.display(), aliased.display());
        let error = rename_in_files(&setting, "old", "fresh", false).unwrap_err();
        assert!(
            error.contains("YAML aliases") && error.contains("made no change"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&main).unwrap(), CONFIG);
        // The file being edited itself using aliases points to kubectl instead.
        let error = rename_in_files(&aliased.display().to_string(), "c", "d", false).unwrap_err();
        assert!(error.contains("kubectl config rename-context"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn rename_moves_context_cluster_user_and_current_context() {
        let out = rename_context(CONFIG, "old", "prod", false, &[])
            .unwrap()
            .unwrap();
        let doc = parsed(&out);
        assert_eq!(names(&doc, "contexts"), ["prod", "other", "third"]);
        assert_eq!(names(&doc, "clusters"), ["prod", "shared"]);
        assert_eq!(names(&doc, "users"), ["prod", "u3", "arn-old-user"]);
        assert_eq!(doc["current-context"].as_str(), Some("prod"));
        assert_eq!(
            doc["contexts"][0]["context"]["cluster"].as_str(),
            Some("prod")
        );
        assert_eq!(doc["contexts"][0]["context"]["user"].as_str(), Some("prod"));
        assert_eq!(
            doc["users"][0]["user"]["exec"]["args"][1].as_str(),
            Some("eu-west-1")
        );
    }
    #[test]
    fn a_shared_cluster_is_copied_so_other_contexts_keep_working() {
        let out = rename_context(CONFIG, "other", "mine", false, &[])
            .unwrap()
            .unwrap();
        let doc = parsed(&out);
        assert_eq!(names(&doc, "clusters"), ["arn-old", "shared", "mine"]);
        assert_eq!(
            doc["contexts"][2]["context"]["cluster"].as_str(),
            Some("shared")
        );
        assert_eq!(
            doc["contexts"][1]["context"]["cluster"].as_str(),
            Some("mine")
        );
    }
    #[test]
    fn name_clashes_and_bad_names_are_refused_and_unknown_contexts_skipped() {
        assert!(rename_context(CONFIG, "old", "other", false, &[]).is_err());
        assert!(rename_context(CONFIG, "old", "shared", false, &[]).is_err());
        assert!(rename_context(CONFIG, "old", "-x", false, &[]).is_err());
        assert!(rename_context(CONFIG, "old", "a b", false, &[]).is_err());
        assert_eq!(
            rename_context(CONFIG, "missing", "x", false, &[]).unwrap(),
            None
        );
        assert!(rename_context("a: &x 1\nb: *x\n", "old", "x", false, &[]).is_err());
    }
    #[test]
    fn names_taken_in_another_kubeconfig_file_are_refused() {
        let other = parsed("contexts:\n- name: ctx-b\n  context: {cluster: c-b, user: u-b}\nclusters:\n- name: c-b\nusers:\n- name: u-b\n");
        let elsewhere = [other];
        for new in ["ctx-b", "c-b", "u-b"] {
            assert!(
                rename_context(CONFIG, "old", new, true, &elsewhere).is_err(),
                "{new}"
            );
        }
        assert!(rename_context(CONFIG, "old", "fresh", false, &elsewhere)
            .unwrap()
            .is_some());
    }
    #[test]
    fn rename_in_files_checks_every_listed_file() {
        let dir =
            std::env::temp_dir().join(format!("pesto-test-kube-multi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, empty) = (dir.join("a"), dir.join("b"), dir.join("empty"));
        std::fs::write(&a, CONFIG).unwrap();
        std::fs::write(
            &b,
            "contexts:\n- name: taken\n  context: {cluster: cb, user: ub}\n",
        )
        .unwrap();
        std::fs::write(&empty, "").unwrap();
        let setting = format!("{}:{}:{}", empty.display(), a.display(), b.display());
        assert!(rename_in_files(&setting, "old", "taken", false).is_err());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), CONFIG);
        rename_in_files(&setting, "old", "free", false).unwrap();
        assert!(std::fs::read_to_string(&a).unwrap().contains("name: free"));
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn a_fresh_sync_replaces_the_unused_copy_it_left_behind() {
        // After a re-sync the context points at a new cluster entry while an unused one
        // already carries the context's name.
        let text = "contexts:\n- name: prod\n  context:\n    cluster: arn-new\n    user: prod\nclusters:\n- name: prod\n  cluster:\n    server: https://stale\n- name: arn-new\n  cluster:\n    server: https://fresh\nusers:\n- name: prod\n  user: {}\n";
        assert!(rename_context(text, "prod", "prod", false, &[]).is_err());
        let doc = parsed(
            &rename_context(text, "prod", "prod", true, &[])
                .unwrap()
                .unwrap(),
        );
        assert_eq!(names(&doc, "clusters"), ["prod"]);
        assert_eq!(
            doc["clusters"][0]["cluster"]["server"].as_str(),
            Some("https://fresh")
        );
    }
    #[test]
    fn delete_removes_the_context_and_only_the_entries_nobody_else_uses() {
        let doc = parsed(&delete_context(CONFIG, "old").unwrap().unwrap());
        assert_eq!(names(&doc, "contexts"), ["other", "third"]);
        assert_eq!(names(&doc, "clusters"), ["shared"]);
        assert_eq!(names(&doc, "users"), ["u3", "arn-old-user"]);
        assert_eq!(doc["current-context"].as_str(), Some(""));
        let doc = parsed(&delete_context(CONFIG, "other").unwrap().unwrap());
        assert_eq!(names(&doc, "clusters"), ["arn-old", "shared"]);
        assert_eq!(names(&doc, "users"), ["arn-old", "u3"]);
        assert_eq!(delete_context(CONFIG, "missing").unwrap(), None);
    }
    #[test]
    fn files_are_replaced_with_a_backup_and_the_same_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pesto-test-kube-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        std::fs::write(&path, CONFIG).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let setting = format!("{}:{}", dir.join("missing").display(), path.display());
        rename_in_files(&setting, "old", "prod", false).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("name: prod"));
        assert_eq!(
            std::fs::read_to_string(dir.join("config.pesto-bak")).unwrap(),
            CONFIG
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(rename_in_files(&setting, "nope", "x", false).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn a_leftover_world_readable_temp_file_is_not_reused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pesto-test-kube-tmp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        std::fs::write(&path, CONFIG).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let temp = dir.join("config.pesto-tmp");
        std::fs::write(&temp, "stale").unwrap();
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644)).unwrap();
        replace(&path, "new: text\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new: text\n");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!temp.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn tidying_a_resync_leaves_one_cluster_and_one_user() {
        let arn = "arn:aws:eks:eu-west-1:111111111111:cluster/main";
        // After `aws eks update-kubeconfig --alias prod-main` for a renamed context: the
        // context points at fresh ARN-named entries and the old ones are unused.
        let renamed = format!("contexts:\n- name: prod-main\n  context:\n    cluster: {arn}\n    user: {arn}\nclusters:\n- name: prod-main\n  cluster: {{server: https://old}}\n- name: {arn}\n  cluster: {{server: https://new}}\nusers:\n- name: prod-main\n  user: {{}}\n- name: {arn}\n  user: {{}}\n");
        // A context never renamed: the AWS CLI overwrote its ARN-named entries in place.
        let plain = format!("contexts:\n- name: pesto-eks-eu-west-1-main\n  context:\n    cluster: {arn}\n    user: {arn}\nclusters:\n- name: {arn}\n  cluster: {{server: https://new}}\nusers:\n- name: {arn}\n  user: {{}}\n");
        for (text, context) in [(renamed, "prod-main"), (plain, "pesto-eks-eu-west-1-main")] {
            let doc = parsed(
                &rename_context(&text, context, context, true, &[])
                    .unwrap()
                    .unwrap(),
            );
            assert_eq!(names(&doc, "clusters"), [context]);
            assert_eq!(names(&doc, "users"), [context]);
            assert_eq!(
                doc["clusters"][0]["cluster"]["server"].as_str(),
                Some("https://new")
            );
        }
    }
    #[test]
    fn eks_contexts_are_recognised_by_the_exec_flags() {
        let view = serde_json::json!({
            "contexts": [
                {"name":"prod","context":{"user":"u","cluster":"prod"}},
                {"name":"stage","context":{"user":"u","cluster":"arn:aws:eks:eu-west-1:222222222222:cluster/prod"}},
                {"name":"plain","context":{"user":"p"}}
            ],
            "users": [
                {"name":"u","user":{"exec":{"args":["--region","eu-west-1","eks","get-token","--cluster-name","prod"]}}},
                {"name":"p","user":{}}
            ]
        });
        let tuple = |c: &str, a: &str| ("eu-west-1".into(), "prod".into(), c.into(), a.into());
        assert_eq!(
            eks_contexts(&view),
            [tuple("prod", ""), tuple("stage", "222222222222")]
        );
        assert_eq!(
            eks_arn_account("arn:aws-cn:eks:cn-north-1:1:cluster/x").as_deref(),
            Some("1")
        );
        assert_eq!(eks_arn_account("arn:aws:iam::1:role/x"), None);
    }
    fn entry<'a>(context: &'a str, server: &'a str) -> EksEntry<'a> {
        EksEntry {
            context,
            cluster: "prod",
            region: "eu-west-1",
            server,
            ca_data: "Q0E=",
            command: "/Applications/Pesto.app/Contents/MacOS/pesto",
        }
    }
    #[test]
    fn eks_imports_write_one_named_entry_of_each_kind() {
        let out =
            write_eks_context("", &entry("pesto-eks-eu-west-1-prod", "https://a"), &[]).unwrap();
        let doc = parsed(&out);
        assert_eq!(doc["kind"].as_str(), Some("Config"));
        assert_eq!(
            doc["current-context"].as_str(),
            Some("pesto-eks-eu-west-1-prod")
        );
        for section in ["contexts", "clusters", "users"] {
            assert_eq!(names(&doc, section), ["pesto-eks-eu-west-1-prod"]);
        }
        assert_eq!(
            doc["clusters"][0]["cluster"]["server"].as_str(),
            Some("https://a")
        );
        assert_eq!(
            doc["clusters"][0]["cluster"]["certificate-authority-data"].as_str(),
            Some("Q0E=")
        );
        let exec = &doc["users"][0]["user"]["exec"];
        assert_eq!(
            exec["command"].as_str(),
            Some("/Applications/Pesto.app/Contents/MacOS/pesto")
        );
        assert_eq!(exec["interactiveMode"].as_str(), Some("Never"));
        // The context is recognised as EKS, as AWS CLI contexts are.
        let view: Value = serde_json::to_value(yaml_json(&doc)).unwrap();
        assert_eq!(
            eks_contexts(&view),
            [(
                "eu-west-1".into(),
                "prod".into(),
                "pesto-eks-eu-west-1-prod".into(),
                String::new()
            )]
        );
    }
    /// A parsed kubeconfig as the JSON `kubectl config view -o json` prints, for these tests.
    fn yaml_json(doc: &Yaml) -> Value {
        match doc {
            Yaml::String(s) => Value::String(s.clone()),
            Yaml::Array(a) => Value::Array(a.iter().map(yaml_json).collect()),
            Yaml::Hash(h) => Value::Object(
                h.iter()
                    .map(|(k, v)| (k.as_str().unwrap().to_owned(), yaml_json(v)))
                    .collect(),
            ),
            _ => Value::Null,
        }
    }
    #[test]
    fn a_sync_replaces_the_context_in_place_and_drops_what_only_it_used() {
        // As the AWS CLI left it: entries named by ARN, a second context after it.
        let text = "current-context: other\ncontexts:\n- name: prod\n  context: {cluster: arn-c, user: arn-u}\n- name: other\n  context: {cluster: shared, user: u2}\nclusters:\n- name: arn-c\n  cluster: {server: https://old}\n- name: shared\n  cluster: {server: https://b}\nusers:\n- name: arn-u\n  user: {exec: {command: aws}}\n- name: u2\n  user: {}\n";
        let doc = parsed(&write_eks_context(text, &entry("prod", "https://new"), &[]).unwrap());
        assert_eq!(names(&doc, "contexts"), ["prod", "other"]);
        assert_eq!(names(&doc, "clusters"), ["shared", "prod"]);
        assert_eq!(names(&doc, "users"), ["u2", "prod"]);
        assert_eq!(
            doc["clusters"][1]["cluster"]["server"].as_str(),
            Some("https://new")
        );
        // A name used by another context, here or in another file, is never taken over.
        let clash = "contexts:\n- name: other\n  context: {cluster: prod, user: u}\nclusters:\n- name: prod\n  cluster: {}\n";
        assert!(write_eks_context(clash, &entry("prod", "https://x"), &[]).is_err());
        let elsewhere = [parsed("users:\n- name: prod\n  user: {}\n")];
        assert!(write_eks_context("", &entry("prod", "https://x"), &elsewhere).is_err());
        assert!(write_eks_context("a: &x 1\nb: *x\n", &entry("prod", "https://x"), &[]).is_err());
    }
    #[test]
    fn eks_imports_go_to_the_file_holding_the_context_or_a_new_first_file() {
        let dir = std::env::temp_dir().join(format!("pesto-test-kube-eks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let new = dir.join("sub/config");
        let path =
            write_eks_in_files(&new.display().to_string(), &entry("prod", "https://a")).unwrap();
        assert_eq!(path, new);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&new).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!dir.join("sub/config.pesto-bak").exists());
        // Writing again keeps a backup of what was there.
        write_eks_in_files(&new.display().to_string(), &entry("prod", "https://b")).unwrap();
        assert!(std::fs::read_to_string(dir.join("sub/config.pesto-bak"))
            .unwrap()
            .contains("https://a"));
        assert!(write_eks_in_files("a:b", &entry("prod", "https://a")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn aws_cli_contexts_can_switch_to_pesto_tokens() {
        let out = use_pesto_credentials(CONFIG, "old", "/new/pesto")
            .unwrap()
            .unwrap();
        let doc = parsed(&out);
        let exec = &doc["users"][0]["user"]["exec"];
        assert_eq!(exec["command"].as_str(), Some("/new/pesto"));
        let args: Vec<&str> = exec["args"]
            .as_vec()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "eks",
                "get-token",
                "--cluster-name",
                "prod",
                "--region",
                "eu-west-1"
            ]
        );
        assert_eq!(
            use_pesto_credentials(CONFIG, "missing", "/p").unwrap(),
            None
        );
        // `third` has no exec plugin, so it is not an EKS context.
        assert!(use_pesto_credentials(CONFIG, "third", "/p").is_err());
    }
    #[test]
    fn contexts_of_a_moved_app_are_found() {
        let view = |command: &str| {
            serde_json::json!({
                "contexts": [{"name": "c", "context": {"user": "u"}}],
                "users": [{"name": "u", "user": {"exec": {"command": command, "args": ["eks", "get-token", "--cluster-name", "x", "--region", "r"]}}}],
            })
        };
        let current = Path::new("/Applications/Pesto.app/Contents/MacOS/pesto");
        assert_eq!(
            moved_pesto_contexts(&view("/gone/Pesto.app/Contents/MacOS/pesto"), current),
            ["c"]
        );
        assert!(moved_pesto_contexts(&view(&current.display().to_string()), current).is_empty());
        // Another app that happens to take the same arguments, and an existing path, are left.
        assert!(moved_pesto_contexts(&view("/gone/bin/aws"), current).is_empty());
        assert!(moved_pesto_contexts(&view("/bin/sh"), Path::new("/x/sh")).is_empty());
        assert_eq!(aws_cli_contexts(&view("/opt/homebrew/bin/aws")), ["c"]);
        assert_eq!(aws_cli_contexts(&view("aws")), ["c"]);
        assert!(aws_cli_contexts(&view(&current.display().to_string())).is_empty());
    }
}
