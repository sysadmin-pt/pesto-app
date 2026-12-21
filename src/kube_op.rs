//! Cluster reads described once. [`KubeOp::kubectl_args`] is the command the command strip
//! and history show, the text Copy puts on the clipboard, and what runs when the read goes
//! through kubectl. A native API path for the same op must answer what that command would.
use crate::backend::{
    interactive_shell_args, kube_args, kube_read_args, pod_log_args, resource_args, ListSelector,
};
use crate::backend::{ALL_NAMESPACES, REQUEST_TIMEOUT};

/// Which kubeconfig, context and namespace a call targets. Empty strings mean kubectl's own
/// defaults; `namespace` may be [`ALL_NAMESPACES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub config: String,
    pub context: String,
    pub namespace: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KubeOp {
    /// `get <resource> -o json`, across namespaces when the target asks for all of them.
    List {
        target: Target,
        resource: &'static str,
        selector: Option<ListSelector>,
    },
    /// `get <resource>/<name> -o yaml` for the YAML tab.
    Get {
        target: Target,
        resource: &'static str,
        name: String,
    },
    /// `top nodes` or `top pods` for the usage charts.
    Top { target: Target, nodes: bool },
    /// `logs <pod>`; `container` may be [`crate::backend::ALL_CONTAINERS`].
    Logs {
        target: Target,
        pod: String,
        container: String,
        previous: bool,
        follow: bool,
    },
    /// `exec -it <pod> [-c <container>] -- /bin/sh` in the embedded terminal.
    Shell {
        target: Target,
        pod: String,
        container: String,
    },
    /// `port-forward <resource>/<name> L:R --address=127.0.0.1`; `resource` is `pods`,
    /// `services` or `deployments`.
    PortForward {
        target: Target,
        resource: &'static str,
        name: String,
        local: u16,
        remote: u16,
    },
}

impl KubeOp {
    /// The kubectl arguments for this op, exactly as the app has always run them.
    pub fn kubectl_args(&self) -> Vec<String> {
        match self {
            Self::List {
                target: t,
                resource,
                selector,
            } => {
                let mut args = resource_args(&t.context, &t.config, &t.namespace, resource);
                match selector {
                    Some(ListSelector::Labels(s)) => args.push(format!("--selector={s}")),
                    Some(ListSelector::Fields(s)) => args.push(format!("--field-selector={s}")),
                    None => {}
                }
                args
            }
            Self::Get {
                target: t,
                resource,
                name,
            } => {
                let mut a = kube_args(&t.context, &t.config, &t.namespace);
                a.extend([
                    "get".into(),
                    format!("{resource}/{name}"),
                    "-o".into(),
                    "yaml".into(),
                    REQUEST_TIMEOUT.into(),
                ]);
                a
            }
            Self::Top { target: t, nodes } => {
                let mut a = kube_read_args(&t.context, &t.config, &t.namespace);
                let what = if *nodes { "nodes" } else { "pods" };
                a.extend(["top".into(), what.into(), "--no-headers".into()]);
                if !nodes && t.namespace == ALL_NAMESPACES {
                    a.push("-A".into());
                }
                a
            }
            Self::Logs {
                target: t,
                pod,
                container,
                previous,
                follow,
            } => {
                let mut a = kube_args(&t.context, &t.config, &t.namespace);
                a.extend(pod_log_args(pod, container, *previous, *follow));
                a
            }
            Self::Shell {
                target: t,
                pod,
                container,
            } => {
                let mut a = kube_args(&t.context, &t.config, &t.namespace);
                a.extend(interactive_shell_args("pods", pod, container));
                a
            }
            Self::PortForward {
                target: t,
                resource,
                name,
                local,
                remote,
            } => {
                let mut a = kube_args(&t.context, &t.config, &t.namespace);
                a.extend([
                    "port-forward".into(),
                    format!("{resource}/{name}"),
                    format!("{local}:{remote}"),
                    "--address=127.0.0.1".into(),
                ]);
                a
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ALL_CONTAINERS;

    fn target(config: &str, namespace: &str) -> Target {
        Target {
            config: config.into(),
            context: "prod".into(),
            namespace: namespace.into(),
        }
    }
    /// The command line as the history shows it; pinned literally so it cannot drift.
    fn line(op: KubeOp) -> String {
        op.kubectl_args().join(" ")
    }

    #[test]
    fn list_commands_are_unchanged() {
        let list = |config: &str, namespace: &str, resource| {
            line(KubeOp::List {
                target: target(config, namespace),
                selector: None,
                resource,
            })
        };
        assert_eq!(
            list("", ALL_NAMESPACES, "pods"),
            "--context prod --request-timeout=15s get pods -o json --all-namespaces"
        );
        assert_eq!(
            list("/k/config", "web", "deployments"),
            "--kubeconfig /k/config --context prod -n web --request-timeout=15s get deployments -o json"
        );
        // Cluster-scoped resources never get --all-namespaces.
        assert_eq!(
            list("", ALL_NAMESPACES, "nodes"),
            "--context prod --request-timeout=15s get nodes -o json"
        );
        assert_eq!(
            list("", "web", "namespaces"),
            "--context prod -n web --request-timeout=15s get namespaces -o json"
        );
    }
    #[test]
    fn get_top_and_logs_commands_are_unchanged() {
        assert_eq!(
            line(KubeOp::Get {
                target: target("", "web"),
                resource: "pods",
                name: "api-1".into(),
            }),
            "--context prod -n web get pods/api-1 -o yaml --request-timeout=15s"
        );
        assert_eq!(
            line(KubeOp::Top {
                target: target("", ALL_NAMESPACES),
                nodes: true,
            }),
            "--context prod --request-timeout=15s top nodes --no-headers"
        );
        assert_eq!(
            line(KubeOp::Top {
                target: target("", ALL_NAMESPACES),
                nodes: false,
            }),
            "--context prod --request-timeout=15s top pods --no-headers -A"
        );
        assert_eq!(
            line(KubeOp::Top {
                target: target("", "web"),
                nodes: false,
            }),
            "--context prod -n web --request-timeout=15s top pods --no-headers"
        );
        assert_eq!(
            line(KubeOp::Logs {
                target: target("", "web"),
                pod: "api-1".into(),
                container: "app".into(),
                previous: true,
                follow: false,
            }),
            "--context prod -n web logs api-1 --tail=500 -c app --previous"
        );
        assert_eq!(
            line(KubeOp::Logs {
                target: target("", "web"),
                pod: "api-1".into(),
                container: ALL_CONTAINERS.into(),
                previous: false,
                follow: true,
            }),
            "--context prod -n web logs api-1 --tail=500 --all-containers=true --prefix --follow"
        );
    }
    #[test]
    fn shell_and_forward_commands_are_unchanged() {
        assert_eq!(
            line(KubeOp::Shell {
                target: target("/k/config", "web"),
                pod: "api-1".into(),
                container: "app".into(),
            }),
            "--kubeconfig /k/config --context prod -n web exec -it api-1 -c app -- /bin/sh"
        );
        assert_eq!(
            line(KubeOp::Shell {
                target: target("", "web"),
                pod: "api-1".into(),
                container: String::new(),
            }),
            "--context prod -n web exec -it api-1 -- /bin/sh"
        );
        assert_eq!(
            line(KubeOp::PortForward {
                target: target("", "web"),
                resource: "services",
                name: "api".into(),
                local: 8080,
                remote: 80,
            }),
            "--context prod -n web port-forward services/api 8080:80 --address=127.0.0.1"
        );
    }
}
