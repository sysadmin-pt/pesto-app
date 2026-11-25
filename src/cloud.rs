use crate::backend::AwsState;
use serde_json::Value;
use std::collections::BTreeMap;

/// An EKS cluster found by scanning an AWS account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cluster {
    pub name: String,
    pub region: String,
    /// AWS account id; empty when it is not known. Teams often reuse one cluster name and
    /// region in every account, so name and region alone do not identify a cluster.
    pub account: String,
}
#[derive(Default)]
pub struct Cloud {
    pub profile: String,
    pub profiles: Vec<String>,
    /// Text typed into the profile picker to narrow the list.
    pub profile_filter: String,
    pub clusters: Vec<Cluster>,
    pub pending: Option<Import>,
    /// EKS clusters already in kubeconfig, with the context each one has there.
    pub imported: Vec<(Cluster, String)>,
    /// Imported contexts whose tokens still come from the AWS CLI.
    pub aws_cli_contexts: Vec<String>,
    /// Profile the sign-in in flight is for; the session takes it when Granted answers.
    pub signing_in: String,
    /// ARN the session signs in as, once AWS has confirmed it.
    pub identity: String,
    /// Context to open once the sign-in in flight finishes.
    pub resume: Option<String>,
    /// Context whose web console opens once the sign-in in flight finishes.
    pub console_after: Option<String>,
    pub status: String,
}
/// Time left on a session for the status bar: `1h 05m`, `42m` or `<1m`.
pub fn time_left(seconds: u64) -> String {
    match seconds {
        0..=59 => "<1m".into(),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}
/// The profile name typed or picked, trimmed, or why it cannot be passed to Granted:
/// empty, starting with `-` (read as a flag) or holding spaces.
pub fn profile_name(text: &str) -> Result<&str, String> {
    let name = text.trim();
    if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_whitespace) {
        return Err("AWS profile names cannot be empty, start with '-' or contain spaces.".into());
    }
    Ok(name)
}
/// The profile to sign in with before opening a context imported from AWS, or `None` when
/// the session already belongs to that profile (or the context is not from AWS).
pub fn login_needed(wanted: Option<&str>, state: &AwsState, signed_in: &str) -> Option<String> {
    let profile = wanted?;
    let valid = matches!(state, AwsState::Active(_)) && signed_in == profile;
    (!valid).then(|| profile.to_owned())
}
/// An import in flight: which cluster, under which context, whether it replaces one
/// that kubeconfig already has, and the profile whose session ran it (empty without one).
pub struct Import {
    pub cluster: Cluster,
    pub context: String,
    pub replaces: bool,
    pub profile: String,
}
/// Profile names declared in an AWS config file: `[default]` and `[profile name]`.
/// `[sso-session …]` and `[services …]` sections are not profiles.
/// The text of `AWS_CONFIG_FILE` or `~/.aws/config`, when there is one to read.
pub fn aws_config() -> Option<String> {
    let path = std::env::var_os("AWS_CONFIG_FILE")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".aws/config"))
        })?;
    std::fs::read_to_string(path).ok()
}
/// The value of `key` in `profile`'s section of an AWS config file.
pub fn aws_profile_value(text: &str, profile: &str, key: &str) -> Option<String> {
    section_value(text, key, |header| {
        let name = header
            .strip_prefix("profile")
            .filter(|n| n.starts_with(char::is_whitespace))
            .map(|n| n.trim().trim_matches('"'))
            .unwrap_or(header);
        name == profile && (header == "default" || header != name)
    })
}
/// The text of `AWS_SHARED_CREDENTIALS_FILE` or `~/.aws/credentials`, when there is one.
pub fn aws_credentials() -> Option<String> {
    let path = std::env::var_os("AWS_SHARED_CREDENTIALS_FILE")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| std::path::Path::new(&home).join(".aws/credentials"))
        })?;
    std::fs::read_to_string(path).ok()
}
/// The value of `key` in `profile`'s section of the shared credentials file, whose sections
/// are named after the profile alone (`[prod]`, not `[profile prod]`).
pub fn aws_credentials_value(text: &str, profile: &str, key: &str) -> Option<String> {
    section_value(text, key, |header| header.trim_matches('"') == profile)
}
/// Profile names in the shared credentials file.
pub fn aws_credentials_profiles(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let header = line.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
            Some(header.trim_matches('"').to_owned()).filter(|n| !n.is_empty())
        })
        .collect()
}
/// The value of `key` in the `[sso-session <session>]` section of an AWS config file.
pub fn aws_sso_session_value(text: &str, session: &str, key: &str) -> Option<String> {
    section_value(text, key, |header| {
        header
            .strip_prefix("sso-session")
            .filter(|n| n.starts_with(char::is_whitespace))
            .is_some_and(|n| n.trim().trim_matches('"') == session)
    })
}
/// The value of `key` in the first section whose header (between the brackets, trimmed)
/// `is_section` accepts.
fn section_value(text: &str, key: &str, is_section: impl Fn(&str) -> bool) -> Option<String> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = is_section(header.trim());
            continue;
        }
        if inside {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == key {
                    return Some(v.trim().to_owned());
                }
            }
        }
    }
    None
}
pub fn aws_config_profiles(text: &str) -> Vec<String> {
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let header = line.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
            if header == "default" {
                return Some(header.to_owned());
            }
            let name = header.strip_prefix("profile")?;
            if !name.starts_with(char::is_whitespace) {
                return None;
            }
            Some(name.trim().trim_matches('"').to_owned()).filter(|n| !n.is_empty())
        })
        .collect();
    names.sort_by_cached_key(|name| name.to_lowercase());
    names.dedup();
    names
}
impl Cloud {
    /// The context kubeconfig already has for `cluster`, found by name, region and account.
    /// For a context whose account is not known (renamed before accounts were recorded),
    /// the profile it was imported with (`profiles`: context → profile) must be `profile`.
    pub fn existing(
        &self,
        cluster: &Cluster,
        profile: &str,
        profiles: &BTreeMap<String, String>,
    ) -> Option<&str> {
        self.imported
            .iter()
            .find(|(c, context)| {
                c.name == cluster.name
                    && c.region == cluster.region
                    && if c.account.is_empty() || cluster.account.is_empty() {
                        profile.is_empty() || profiles.get(context).is_none_or(|p| p == profile)
                    } else {
                        c.account == cluster.account
                    }
            })
            .map(|(_, context)| context.as_str())
    }
    /// The import for `cluster`, run with the session of `profile` (empty without one). It
    /// reuses the context kubeconfig already has for that cluster, so syncing again
    /// overwrites that entry instead of adding a second one. A cluster of another account
    /// never takes over a context: it gets a new one, named after its account if needed.
    pub fn import(
        &self,
        cluster: &Cluster,
        profile: &str,
        profiles: &BTreeMap<String, String>,
    ) -> Import {
        let existing = self.existing(cluster, profile, profiles).map(str::to_owned);
        let context = existing.clone().unwrap_or_else(|| {
            let taken = |name: &str| self.imported.iter().any(|(_, c)| c == name);
            let base = cluster.context();
            let mut name = base.clone();
            if taken(&name) && !cluster.account.is_empty() {
                name = format!("{base}-{}", cluster.account);
            }
            let mut n = 2;
            while taken(&name) {
                name = format!("{base}-{n}");
                n += 1;
            }
            name
        });
        Import {
            cluster: cluster.clone(),
            replaces: existing.is_some(),
            context,
            profile: profile.to_owned(),
        }
    }
    /// Records a sign-in to `profile` replacing a session for `previous`. Returns true when
    /// the account changes: the cluster list is then cleared, as it is the other account's.
    pub fn begin_sign_in(&mut self, profile: &str, previous: &str) -> bool {
        self.profile = profile.to_owned();
        self.signing_in = profile.to_owned();
        let changed = profile != previous;
        if changed {
            self.clusters.clear();
        }
        changed
    }
    /// Reads every profile from `AWS_CONFIG_FILE` or `~/.aws/config`, and those that only
    /// the shared credentials file declares. A missing or unreadable file just means no
    /// profiles to offer.
    pub fn load_profiles(&mut self) {
        let mut profiles = aws_config()
            .map(|text| aws_config_profiles(&text))
            .unwrap_or_default();
        profiles.extend(
            aws_credentials()
                .map(|text| aws_credentials_profiles(&text))
                .unwrap_or_default(),
        );
        profiles.sort_by_cached_key(|name| name.to_lowercase());
        profiles.dedup();
        self.profiles = profiles;
    }
    /// Clusters from [`crate::backend::discover_eks`] output.
    pub fn parse(&self, text: &str) -> Result<Vec<Cluster>, String> {
        let v: Value =
            serde_json::from_str(text).map_err(|e| format!("Invalid cloud response: {e}"))?;
        let items = v["clusters"]
            .as_array()
            .ok_or("Cloud response did not contain a cluster list")?;
        let account = v["account"].as_str().unwrap_or("").trim().to_owned();
        items
            .iter()
            .map(|v| {
                let string = |key: &str| {
                    v[key]
                        .as_str()
                        .map(|s| s.trim().to_owned())
                        .ok_or_else(|| format!("Cluster missing {key}"))
                };
                Ok(Cluster {
                    name: string("name")?,
                    region: string("region")?,
                    account: account.clone(),
                })
            })
            .collect()
    }
    /// Regions the scan could not list, so the UI can say the result is incomplete.
    pub fn failed_regions(&self, text: &str) -> Vec<String> {
        serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|v| {
                v["failed"].as_array().map(|list| {
                    list.iter()
                        .filter_map(|r| r.as_str().map(str::to_owned))
                        .collect()
                })
            })
            .unwrap_or_default()
    }
}
impl Cluster {
    pub fn context(&self) -> String {
        format!("pesto-eks-{}-{}", self.region, self.name)
    }
}
impl Import {
    /// The `aws eks update-kubeconfig` command the import stands for, as the history shows
    /// it; Pesto writes the entries itself. Refused for a `KUBECONFIG` list of files.
    pub fn connect(&self, config: &str) -> Result<Vec<String>, String> {
        let config = config.trim();
        if config.contains(':') {
            return Err("Choose a single kubeconfig file for cloud imports".into());
        }
        let mut args: Vec<String> = [
            "eks",
            "update-kubeconfig",
            "--name",
            &self.cluster.name,
            "--region",
            &self.cluster.region,
            "--alias",
            &self.context,
        ]
        .map(String::from)
        .to_vec();
        if !config.is_empty() {
            args.extend(["--kubeconfig".into(), config.into()]);
        }
        Ok(args)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_values_are_read_from_their_own_section() {
        let config = "[default]\ngranted_color = blue\n[profile prod]\nregion = eu-west-1\ngranted_color = red\n[sso-session prod]\ngranted_icon = pet\n[profile dev]\n";
        let value = |p, k| aws_profile_value(config, p, k);
        assert_eq!(value("prod", "granted_color").as_deref(), Some("red"));
        assert_eq!(value("prod", "granted_icon"), None);
        assert_eq!(value("default", "granted_color").as_deref(), Some("blue"));
        assert_eq!(value("dev", "granted_color"), None);
    }
    #[test]
    fn profile_names_are_trimmed_and_blank_ones_refused() {
        assert_eq!(profile_name("  prod \n"), Ok("prod"));
        for bad in ["", "   ", "-x", "a b"] {
            assert!(profile_name(bad).is_err(), "{bad:?}");
        }
    }
    #[test]
    fn discovery_and_import_preserve_cloud_identity() {
        let text = r#"{"account":"111111111111","clusters":[{"region":"eu-west-1","name":"prod"}],"failed":[]}"#;
        let cluster = Cloud::default().parse(text).unwrap().remove(0);
        assert_eq!(cluster.account, "111111111111");
        let import = Cloud::default().import(&cluster, "prod", &BTreeMap::new());
        assert_eq!(import.profile, "prod");
        let args = import.connect("/tmp/my config").unwrap();
        assert!(args.contains(&"prod".into()) && args.contains(&"eu-west-1".into()));
        assert!(args.contains(&"/tmp/my config".into()));
        assert!(!args.contains(&"--user-alias".into()));
        assert!(Cloud::default().parse("{}").is_err());
        assert!(import.connect("a:b").is_err());
    }
    #[test]
    fn signing_in_to_another_account_drops_the_cluster_list() {
        let cluster = Cluster {
            name: "main".into(),
            region: "eu-west-1".into(),
            account: String::new(),
        };
        let mut cloud = Cloud {
            clusters: vec![cluster],
            ..Default::default()
        };
        assert!(
            !cloud.begin_sign_in("prod", "prod"),
            "renewing keeps the list"
        );
        assert_eq!(cloud.clusters.len(), 1);
        assert!(cloud.begin_sign_in("staging", "prod"));
        assert!(cloud.clusters.is_empty());
        assert_eq!(
            (cloud.profile.as_str(), cloud.signing_in.as_str()),
            ("staging", "staging")
        );
    }
    #[test]
    fn time_left_is_short_and_readable() {
        assert_eq!(time_left(0), "<1m");
        assert_eq!(time_left(59), "<1m");
        assert_eq!(time_left(60), "1m");
        assert_eq!(time_left(3599), "59m");
        assert_eq!(time_left(3900), "1h 05m");
    }
    #[test]
    fn opening_an_aws_cluster_needs_a_session_for_its_own_profile() {
        let active = AwsState::Active(Some(60));
        assert_eq!(login_needed(None, &AwsState::None, ""), None);
        assert_eq!(login_needed(Some("prod"), &active, "prod"), None);
        assert_eq!(
            login_needed(Some("prod"), &active, "dev").as_deref(),
            Some("prod")
        );
        assert_eq!(
            login_needed(Some("prod"), &AwsState::None, "prod").as_deref(),
            Some("prod")
        );
        assert_eq!(
            login_needed(Some("prod"), &AwsState::Expired, "prod").as_deref(),
            Some("prod")
        );
    }
    #[test]
    fn syncing_again_reuses_the_existing_context_name() {
        let cluster = Cluster {
            name: "prod".into(),
            region: "eu-west-1".into(),
            account: "111111111111".into(),
        };
        let cloud = Cloud {
            imported: vec![(cluster.clone(), "my-prod".into())],
            ..Default::default()
        };
        let none = BTreeMap::new();
        let import = cloud.import(&cluster, "", &none);
        assert!(import.replaces);
        let args = import.connect("").unwrap();
        let after = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();
        assert_eq!(after("--alias"), "my-prod");
        // The AWS CLI names the user after the cluster ARN, as it did the first time, so
        // re-syncing overwrites that entry instead of leaving it behind.
        assert!(!args.contains(&"--user-alias".into()));
        let other = Cluster {
            name: "dev".into(),
            ..cluster
        };
        assert!(!cloud.import(&other, "", &none).replaces);
    }
    #[test]
    fn a_cluster_of_another_account_never_takes_over_a_context() {
        let prod = Cluster {
            name: "main".into(),
            region: "eu-west-1".into(),
            account: "111111111111".into(),
        };
        let staging = Cluster {
            account: "222222222222".into(),
            ..prod.clone()
        };
        let profiles: BTreeMap<String, String> =
            [("prod-main".to_owned(), "prod".to_owned())].into();
        let cloud = Cloud {
            imported: vec![(prod.clone(), "prod-main".into())],
            ..Default::default()
        };
        assert_eq!(cloud.existing(&prod, "prod", &profiles), Some("prod-main"));
        let import = cloud.import(&staging, "staging", &profiles);
        assert!(!import.replaces);
        assert_eq!(import.context, "pesto-eks-eu-west-1-main");
        // Two un-renamed contexts would share the default name: the second gets its account.
        let cloud = Cloud {
            imported: vec![(prod.clone(), prod.context())],
            ..Default::default()
        };
        let import = cloud.import(&staging, "staging", &BTreeMap::new());
        assert!(!import.replaces);
        assert_eq!(import.context, "pesto-eks-eu-west-1-main-222222222222");
        // A context renamed before accounts were recorded is matched by its profile.
        let legacy = Cloud {
            imported: vec![(
                Cluster {
                    account: String::new(),
                    ..prod.clone()
                },
                "prod-main".into(),
            )],
            ..Default::default()
        };
        assert!(legacy.import(&prod, "prod", &profiles).replaces);
        assert!(!legacy.import(&staging, "staging", &profiles).replaces);
    }
    #[test]
    fn cluster_contexts_are_stable_slugs_and_user_input_is_trimmed() {
        let cluster = Cloud::default()
            .parse(r#"{"clusters":[{"region":" eu-west-1 ","name":"prod"}]}"#)
            .unwrap()
            .remove(0);
        assert_eq!(cluster.region, "eu-west-1");
        assert_eq!(cluster.context(), "pesto-eks-eu-west-1-prod");
        assert!(cluster.context().chars().all(|c| c != ' ' && c != ':'));
    }
    #[test]
    fn aws_config_lists_every_profile_and_nothing_else() {
        let text = "# comment\n[default]\nregion=eu-west-1\n\n[profile prod-admin]\nsso_session=corp\n[ profile  dev ]\n[sso-session corp]\nsso_start_url=x\n[services s3]\n[profile prod-admin]\n[profile Zeta]\n[profile]\n";
        assert_eq!(
            aws_config_profiles(text),
            ["default", "dev", "prod-admin", "Zeta"]
        );
        assert!(aws_config_profiles("").is_empty());
        let credentials = "[prod]\naws_access_key_id = AKID\n[profile prod]\nx = 1\n";
        assert_eq!(
            aws_credentials_profiles(credentials),
            ["prod", "profile prod"]
        );
        assert_eq!(
            aws_credentials_value(credentials, "prod", "aws_access_key_id").as_deref(),
            Some("AKID")
        );
        assert_eq!(
            aws_profile_value(credentials, "prod", "aws_access_key_id"),
            None
        );
    }
    #[test]
    fn discovery_reports_skipped_regions() {
        let c = Cloud::default();
        let text = r#"{"clusters":[{"region":"eu-west-1","name":"a"},{"region":"us-east-1","name":"b"}],"failed":["ap-south-2"]}"#;
        let found = c.parse(text).unwrap();
        assert_eq!(
            found.iter().map(|c| c.region.as_str()).collect::<Vec<_>>(),
            ["eu-west-1", "us-east-1"]
        );
        assert_eq!(c.failed_regions(text), ["ap-south-2"]);
        assert!(c.failed_regions("not json").is_empty());
    }
}
