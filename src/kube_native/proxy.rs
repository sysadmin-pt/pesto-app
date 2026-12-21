//! Which proxy, if any, a native read goes through, decided the way kubectl decides it
//! (issue #15).
//!
//! kubectl is a Go program: a kubeconfig `proxy-url` wins and is used for every request; without
//! one, Go's `ProxyFromEnvironment` reads `HTTPS_PROXY`/`https_proxy` for `https://` servers and
//! `HTTP_PROXY`/`http_proxy` for `http://` ones, never proxies `localhost` or loopback addresses,
//! and skips hosts that `NO_PROXY`/`no_proxy` names. `ALL_PROXY` is ignored. kube reads the
//! environment differently (only `HTTPS_PROXY`, `NO_PROXY` also against `proxy-url`, stricter
//! `NO_PROXY` parsing), so Pesto decides here and sets the result on the client's config.

/// Schemes kube's client can tunnel through (with the `http-proxy` and `socks5` features).
/// Go also knows `socks5h`; anything else is left to kubectl.
const SUPPORTED: &[&str] = &["http", "https", "socks5"];

/// The proxy for `server`, `None` to connect directly, or why kubectl must answer instead.
/// `env` looks up an environment variable (`std::env::var` outside tests).
pub(super) fn resolve(
    server: &str,
    proxy_url: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    if let Some(proxy) = proxy_url.map(str::trim).filter(|p| !p.is_empty()) {
        // client-go accepts only these in proxy-url, and uses it for every request.
        return match scheme(proxy) {
            Some(s) if SUPPORTED.contains(&s.as_str()) => Ok(Some(proxy.to_owned())),
            _ => {
                Err("the cluster's proxy-url uses a scheme the API client does not support".into())
            }
        };
    }
    let Some(target) = Target::parse(server) else {
        // kube reports an unreadable server URL with its own message.
        return Ok(None);
    };
    let any = |names: [&str; 2]| {
        names
            .into_iter()
            .find_map(|n| env(n).filter(|v| !v.is_empty()))
    };
    let proxy = match target.scheme.as_str() {
        "https" => any(["HTTPS_PROXY", "https_proxy"]),
        "http" => any(["HTTP_PROXY", "http_proxy"]),
        _ => None,
    };
    let Some(proxy) = proxy else {
        return Ok(None);
    };
    if !target.uses_proxy(any(["NO_PROXY", "no_proxy"]).as_deref().unwrap_or("")) {
        return Ok(None);
    }
    if target.scheme == "http" {
        // Go sends plain-http requests to the proxy in absolute form; kube would CONNECT.
        return Err("the API server uses plain http behind a proxy".into());
    }
    // Go reads a bare `host:port` as an http proxy.
    let proxy = if proxy.contains("://") {
        proxy
    } else {
        format!("http://{proxy}")
    };
    match scheme(&proxy) {
        Some(s) if SUPPORTED.contains(&s.as_str()) => Ok(Some(proxy)),
        _ => {
            Err("the proxy in the environment uses a scheme the API client does not support".into())
        }
    }
}

/// Whether kube itself will look at the proxy environment when it builds a client, so Pesto must
/// check that kube can read it (kube rejects `NO_PROXY` values Go accepts, such as `a,,b`).
pub(super) fn kube_reads_proxy_env(
    proxy_url: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> bool {
    let set = |n: &str| env(n).is_some_and(|v| !v.is_empty());
    let proxy =
        proxy_url.is_some_and(|p| !p.is_empty()) || set("HTTPS_PROXY") || set("https_proxy");
    proxy && (set("NO_PROXY") || set("no_proxy"))
}

/// The scheme of a URL, lowercased.
fn scheme(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    (!scheme.is_empty() && !rest.is_empty()).then(|| scheme.to_ascii_lowercase())
}

/// The parts of the API server URL that proxy selection looks at.
struct Target {
    scheme: String,
    /// Lowercase, without IPv6 brackets.
    host: String,
    /// Explicit or the scheme's default, like Go's `canonicalAddr`.
    port: String,
}
impl Target {
    fn parse(url: &str) -> Option<Self> {
        let scheme = scheme(url)?;
        let rest = url.split_once("://")?.1;
        let authority = rest.split(['/', '?', '#']).next()?;
        let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
        let (host, port) = split_host_port(authority);
        if host.is_empty() {
            return None;
        }
        let port = match port {
            Some(p) => p.to_owned(),
            None if scheme == "https" => "443".into(),
            None => "80".into(),
        };
        Some(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
        })
    }

    /// Go's `useProxy`: loopback is never proxied, then `NO_PROXY` is checked.
    fn uses_proxy(&self, no_proxy: &str) -> bool {
        let ip = self.host.parse::<std::net::IpAddr>().ok();
        if self.host == "localhost" || ip.is_some_and(|ip| ip.is_loopback()) {
            return false;
        }
        for entry in no_proxy.split(',') {
            let entry = entry.trim().to_ascii_lowercase();
            if entry.is_empty() {
                continue;
            }
            if entry == "*" {
                return false;
            }
            if let Some(net) = Cidr::parse(&entry) {
                if ip.is_some_and(|ip| net.contains(ip)) {
                    return false;
                }
                continue;
            }
            let (host, port) = match split_host_port(&entry) {
                (h, Some(p)) => (h, p),
                _ => (entry.trim_start_matches('[').trim_end_matches(']'), ""),
            };
            if host.is_empty() {
                continue;
            }
            let port_matches = port.is_empty() || port == self.port;
            if let Ok(entry_ip) = host.parse::<std::net::IpAddr>() {
                if ip == Some(entry_ip) && port_matches {
                    return false;
                }
                continue;
            }
            // `foo.com` matches foo.com and its subdomains; `.foo.com` and `*.foo.com` only
            // the subdomains.
            let host = host.strip_prefix('*').unwrap_or(host);
            let (suffix, exact) = match host.strip_prefix('.') {
                Some(_) => (host.to_owned(), None),
                None => (format!(".{host}"), Some(host)),
            };
            if (self.host.ends_with(&suffix) || exact == Some(self.host.as_str())) && port_matches {
                return false;
            }
        }
        true
    }
}

/// `host:port`, `[v6]:port`, `[v6]`, a bare IPv6 address or a bare host.
fn split_host_port(authority: &str) -> (&str, Option<&str>) {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return (authority, None);
        };
        return (host, after.strip_prefix(':').filter(|p| !p.is_empty()));
    }
    match authority.rsplit_once(':') {
        // More than one colon without brackets is a bare IPv6 address.
        Some((host, port)) if !host.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, Some(port).filter(|p| !p.is_empty()))
        }
        _ => (authority, None),
    }
}

/// An address block in `NO_PROXY`, such as `10.0.0.0/8` or `fd00::/8`.
struct Cidr {
    net: std::net::IpAddr,
    bits: u32,
}
impl Cidr {
    fn parse(entry: &str) -> Option<Self> {
        let (net, bits) = entry.split_once('/')?;
        let net: std::net::IpAddr = net.parse().ok()?;
        let bits: u32 = bits.parse().ok()?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        (bits <= max).then_some(Self { net, bits })
    }
    fn contains(&self, ip: std::net::IpAddr) -> bool {
        use std::net::IpAddr::{V4, V6};
        let (a, b, width) = match (self.net, ip) {
            (V4(n), V4(i)) => (u32::from(n) as u128, u32::from(i) as u128, 32),
            (V6(n), V6(i)) => (u128::from(n), u128::from(i), 128),
            _ => return false,
        };
        if self.bits == 0 {
            return true;
        }
        let shift = width - self.bits;
        (a >> shift) == (b >> shift)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }
    const EKS: &str = "https://ABC.gr7.eu-west-1.eks.amazonaws.com";

    #[test]
    fn no_proxy_anywhere_connects_directly() {
        assert_eq!(resolve(EKS, None, env(&[])), Ok(None));
        // Go ignores ALL_PROXY, and HTTP_PROXY does not apply to https servers.
        let vars = [
            ("ALL_PROXY", "socks5://p:1080"),
            ("HTTP_PROXY", "http://p:3128"),
        ];
        assert_eq!(resolve(EKS, None, env(&vars)), Ok(None));
        // An empty variable counts as unset, and the lowercase one is used next.
        let vars = [("HTTPS_PROXY", ""), ("https_proxy", "http://p:3128")];
        assert_eq!(
            resolve(EKS, None, env(&vars)),
            Ok(Some("http://p:3128".into()))
        );
    }

    #[test]
    fn https_proxy_is_used_and_uppercase_wins() {
        let vars = [
            ("HTTPS_PROXY", "http://up:3128"),
            ("https_proxy", "http://low:3128"),
        ];
        assert_eq!(
            resolve(EKS, None, env(&vars)),
            Ok(Some("http://up:3128".into()))
        );
        let bare = [("HTTPS_PROXY", "proxy.corp:3128")];
        assert_eq!(
            resolve(EKS, None, env(&bare)),
            Ok(Some("http://proxy.corp:3128".into()))
        );
        for proxy in [
            "https://p:443",
            "socks5://p:1080",
            "http://user:pa%40ss@p:3128",
        ] {
            let vars = [("HTTPS_PROXY", proxy)];
            assert_eq!(resolve(EKS, None, env(&vars)), Ok(Some(proxy.into())));
        }
        let socks5h = [("HTTPS_PROXY", "socks5h://p:1080")];
        assert!(resolve(EKS, None, env(&socks5h))
            .unwrap_err()
            .contains("scheme"));
    }

    #[test]
    fn loopback_servers_are_never_proxied_from_the_environment() {
        let vars = [("HTTPS_PROXY", "http://p:3128")];
        for server in [
            "https://127.0.0.1:6443",
            "https://127.1.2.3:6443",
            "https://localhost:6443",
            "https://[::1]:6443",
        ] {
            assert_eq!(resolve(server, None, env(&vars)), Ok(None), "{server}");
        }
        // localhost.example is not localhost.
        assert!(resolve("https://localhost.example", None, env(&vars))
            .unwrap()
            .is_some());
    }

    #[test]
    fn no_proxy_follows_go() {
        let proxied = |server: &str, no_proxy: &str| {
            let vars = [("HTTPS_PROXY", "http://p:3128"), ("NO_PROXY", no_proxy)];
            resolve(server, None, env(&vars)).unwrap().is_some()
        };
        // Domains: bare names match themselves and subdomains; dotted ones only subdomains.
        assert!(!proxied("https://corp.example", "corp.example"));
        assert!(!proxied("https://k8s.corp.example", "corp.example"));
        assert!(proxied("https://notcorp.example", "corp.example"));
        assert!(proxied("https://corp.example", ".corp.example"));
        assert!(!proxied("https://k8s.corp.example", ".corp.example"));
        assert!(!proxied("https://k8s.corp.example", "*.corp.example"));
        assert!(!proxied("https://K8S.Corp.Example", "corp.example"));
        // Ports: an entry with a port only matches that port; the default is 443.
        assert!(!proxied(
            "https://k8s.corp.example:6443",
            "corp.example:6443"
        ));
        assert!(proxied("https://k8s.corp.example", "corp.example:6443"));
        assert!(!proxied("https://k8s.corp.example", "corp.example:443"));
        // Addresses and blocks.
        assert!(!proxied("https://10.1.2.3:6443", "10.0.0.0/8"));
        assert!(proxied("https://11.1.2.3:6443", "10.0.0.0/8"));
        assert!(!proxied("https://192.168.1.5", "192.168.1.5"));
        assert!(!proxied("https://[fd00::5]:6443", "fd00::/8"));
        assert!(!proxied("https://[fd00::5]:6443", "[fd00::5]:6443"));
        // Wildcard anywhere in the list, spaces, and empty entries (which kube rejects).
        assert!(!proxied(EKS, "foo, *"));
        assert!(!proxied(EKS, " ,, eks.amazonaws.com ,"));
        assert!(proxied(EKS, "amazonaws.org"));
        let lower = [
            ("HTTPS_PROXY", "http://p:3128"),
            ("no_proxy", ".amazonaws.com"),
        ];
        assert_eq!(resolve(EKS, None, env(&lower)), Ok(None));
    }

    #[test]
    fn kubeconfig_proxy_url_wins_over_the_environment_and_no_proxy() {
        let vars = [
            ("HTTPS_PROXY", "http://env:3128"),
            ("NO_PROXY", "127.0.0.1,eks.amazonaws.com"),
        ];
        let proxy = Some("socks5://cfg:1080");
        assert_eq!(
            resolve(EKS, proxy, env(&vars)),
            Ok(Some("socks5://cfg:1080".into()))
        );
        // client-go uses proxy-url for loopback servers too.
        assert_eq!(
            resolve("https://127.0.0.1:6443", proxy, env(&vars)),
            Ok(Some("socks5://cfg:1080".into()))
        );
        assert!(resolve(EKS, Some("ftp://p"), env(&[])).is_err());
        assert!(resolve(EKS, Some("p:3128"), env(&[])).is_err());
        assert_eq!(resolve(EKS, Some(" "), env(&[])), Ok(None));
    }

    #[test]
    fn plain_http_servers_behind_a_proxy_go_to_kubectl() {
        let vars = [("HTTP_PROXY", "http://p:3128")];
        assert!(resolve("http://k8s.corp.example:8080", None, env(&vars)).is_err());
        assert_eq!(resolve("http://127.0.0.1:8080", None, env(&vars)), Ok(None));
        // HTTPS_PROXY does not apply to http servers.
        let vars = [("HTTPS_PROXY", "http://p:3128")];
        assert_eq!(
            resolve("http://k8s.corp.example", None, env(&vars)),
            Ok(None)
        );
    }

    #[test]
    fn kube_reads_the_environment_only_with_a_proxy_and_no_proxy() {
        assert!(!kube_reads_proxy_env(None, env(&[("NO_PROXY", "a")])));
        assert!(!kube_reads_proxy_env(
            None,
            env(&[("HTTPS_PROXY", "http://p")])
        ));
        assert!(kube_reads_proxy_env(
            None,
            env(&[("https_proxy", "http://p"), ("no_proxy", "a")])
        ));
        assert!(kube_reads_proxy_env(
            Some("http://p"),
            env(&[("NO_PROXY", "a")])
        ));
    }
}
