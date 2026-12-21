//! Background command execution. Each job runs one external program on its own
//! thread and reports back through a channel; the UI polls `finished`.
use crate::backend::{run_config, AwsEnv};
use eframe::egui;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    Contexts,
    Resources,
    Namespaces,
    Helm,
    Detail,
    Logs,
    Pods,
    /// A followed log stream; tracked in the history by a [`LiveRecord`], never run as a job.
    LogFollow,
    /// A port-forward; tracked by a [`LiveRecord`].
    PortForward,
    /// An embedded-terminal session (shell, node debug, Run kubectl); tracked by a [`LiveRecord`].
    Shell,
    NodeMetrics,
    PodMetrics,
    Diff,
    Operation,
    Cleanup,
    AwsSignIn,
    AwsConsole,
    AwsIdentity,
    CloudDiscover,
    CloudConnect,
    InstallTools,
}
impl JobKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Contexts => "Loading contexts",
            Self::Resources => "Loading resources",
            Self::Namespaces => "Loading namespaces",
            Self::Helm => "Loading Helm releases",
            Self::Detail => "Loading manifest",
            Self::Logs => "Loading logs",
            Self::Pods => "Loading pods",
            Self::LogFollow => "Following logs",
            Self::PortForward => "Port forward",
            Self::Shell => "Terminal session",
            Self::NodeMetrics => "Node metrics",
            Self::PodMetrics => "Pod metrics",
            Self::Diff => "Preview",
            Self::Operation => "Operation",
            Self::Cleanup => "Debug pod cleanup",
            Self::AwsSignIn => "AWS sign-in",
            Self::AwsConsole => "AWS console",
            Self::AwsIdentity => "AWS identity",
            Self::CloudDiscover => "Cluster discovery",
            Self::CloudConnect => "Cluster import",
            Self::InstallTools => "Tool setup",
        }
    }
    pub fn is_sign_in(self) -> bool {
        self == Self::AwsSignIn
    }
    /// Jobs that describe the current view; they are dropped when the view changes. The
    /// namespace list belongs to the cluster, not the view, so a page change keeps it loading.
    pub fn is_view(self) -> bool {
        matches!(
            self,
            Self::Resources
                | Self::Helm
                | Self::Detail
                | Self::Logs
                | Self::Pods
                | Self::NodeMetrics
                | Self::PodMetrics
                | Self::Diff
        )
    }
}

/// The command currently being run, for the bottom command strip.
#[derive(Clone)]
pub struct ActiveCommand {
    pub kind: JobKind,
    pub program: String,
    pub args: Vec<String>,
    pub has_input: bool,
    pub elapsed: Duration,
}
impl ActiveCommand {
    /// Shell-like rendering for display only; arguments are never re-parsed.
    pub fn display(&self) -> String {
        format_command(&self.program, &self.args, self.has_input)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CommandStatus {
    Running,
    Ok,
    Failed,
    Cancelled,
}
/// One command this app started, kept for the command history window.
#[derive(Clone)]
pub struct CommandRecord {
    pub id: u64,
    pub kind: JobKind,
    pub program: String,
    pub args: Vec<String>,
    pub has_input: bool,
    pub started: Instant,
    pub status: CommandStatus,
    pub duration: Option<Duration>,
    /// Set when the Kubernetes API answered instead of the command: the HTTP request made.
    /// The command is still what is shown and copied, since it returns the same data.
    pub api: Option<String>,
}
impl CommandRecord {
    pub fn display(&self) -> String {
        format_command(&self.program, &self.args, self.has_input)
    }
}
fn format_command(program: &str, args: &[String], has_input: bool) -> String {
    let mut command = program.to_owned();
    for arg in args {
        command.push(' ');
        command.push_str(&quote_arg(arg));
    }
    if has_input {
        command.push_str("  (manifest/values on stdin)");
    }
    command
}
fn quote_arg(arg: &str) -> String {
    if arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_whitespace() || "'\"$`&|;<>".contains(c))
    {
        crate::backend::shell_quote(arg)
    } else {
        arg.to_owned()
    }
}
/// End state of a [`LiveRecord`], shared with [`Jobs`] which copies it into the history.
type LiveEnd = Arc<Mutex<Option<(CommandStatus, Instant)>>>;
/// History entry of a long-running process the app owns outside the job list: a followed
/// log, a port-forward or a terminal session. It shows Running until [`LiveRecord::end`]
/// reports how the process exited; dropping it unended records Cancelled, so every way its
/// owner goes away (Stop, closing the window, switching cluster) ends the entry.
pub struct LiveRecord(LiveEnd);
impl LiveRecord {
    /// The process exited by itself; `ok` is whether it exited successfully.
    pub fn end(&self, ok: bool) {
        let status = if ok {
            CommandStatus::Ok
        } else {
            CommandStatus::Failed
        };
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert((status, Instant::now()));
    }
}
impl Drop for LiveRecord {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert((CommandStatus::Cancelled, Instant::now()));
    }
}
/// Keep native metrics typed instead of formatting and reparsing kubectl columns.
#[derive(Debug)]
pub enum JobOutput {
    Text(String),
    Nodes(Vec<crate::metrics::NodeUsage>),
    Pods(Vec<crate::metrics::PodUsage>),
}

struct Job {
    id: u64,
    kind: JobKind,
    program: String,
    args: Vec<String>,
    has_input: bool,
    started: Instant,
    rx: Receiver<Result<JobOutput, String>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Job {
    fn drop(&mut self) {
        // A dropped job must not leave its process running.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub const HISTORY_LIMIT: usize = 30;

#[derive(Default)]
pub struct Jobs {
    jobs: Vec<Job>,
    records: Vec<CommandRecord>,
    /// Records whose [`LiveRecord`] has not been seen ending yet.
    live: Vec<(u64, LiveEnd)>,
    next_id: u64,
}
impl Jobs {
    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }
    pub fn running(&self, kind: JobKind) -> bool {
        self.jobs.iter().any(|j| j.kind == kind)
    }
    pub fn history(&self) -> &[CommandRecord] {
        &self.records
    }
    /// Adds a Running history entry for a long-running process (`program`, `args` as the user
    /// would type them). The caller keeps the handle for as long as the process lives. It is
    /// not a job: it does not show in the command strip or make [`Jobs::busy`] true.
    pub fn track(&mut self, kind: JobKind, program: &str, args: Vec<String>) -> LiveRecord {
        let id = self.push_record(kind, program, args, false, Instant::now());
        let end = LiveEnd::default();
        self.live.push((id, end.clone()));
        LiveRecord(end)
    }
    /// Like [`Jobs::track`] for a stream answered through the Kubernetes API (a page watch):
    /// `request` is the HTTP requests made instead of the command, shown with it.
    pub fn track_api(
        &mut self,
        kind: JobKind,
        program: &str,
        args: Vec<String>,
        request: String,
    ) -> LiveRecord {
        let record = self.track(kind, program, args);
        if let Some(last) = self.records.last_mut() {
            last.api = Some(request);
        }
        record
    }
    /// Copies the end state of every finished [`LiveRecord`] into its history entry.
    fn sync_live(&mut self) {
        let records = &mut self.records;
        self.live.retain(|(id, end)| {
            let Some(record) = records.iter_mut().find(|r| r.id == *id) else {
                return false; // Dropped from the history; nothing left to update.
            };
            match *end.lock().unwrap_or_else(|e| e.into_inner()) {
                Some((status, at)) => {
                    record.status = status;
                    record.duration = Some(at.saturating_duration_since(record.started));
                    false
                }
                None => true,
            }
        });
    }
    fn push_record(
        &mut self,
        kind: JobKind,
        program: &str,
        args: Vec<String>,
        has_input: bool,
        started: Instant,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.records.push(CommandRecord {
            id,
            kind,
            program: program.to_owned(),
            args,
            has_input,
            started,
            status: CommandStatus::Running,
            duration: None,
            api: None,
        });
        if self.records.len() > HISTORY_LIMIT {
            self.records.remove(0);
        }
        id
    }
    pub fn clear_history(&mut self) {
        self.records.clear();
    }
    /// Starts a job with the AWS credentials `aws`, chosen by the caller when it starts the
    /// job. A newer job of the same kind supersedes (and kills) the older one, so a slow
    /// answer can never overwrite the result of a later request.
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        kind: JobKind,
        program: &str,
        args: Vec<String>,
        input: Option<String>,
        aws: AwsEnv,
    ) {
        let has_input = input.is_some();
        let (run, shown) = (program.to_owned(), args.clone());
        self.start_task(ctx, kind, program, args, has_input, move |flag| {
            // Exercise the real queue and history without deleting pods in tests.
            #[cfg(test)]
            if kind == JobKind::Cleanup {
                return Ok("deleted".into());
            }
            run_config(&run, &shown, input, flag, &aws)
        });
    }
    /// Like [`Jobs::start`] for work that takes several commands. `program` and `args` are
    /// only what the history shows; `task` does the work and should stop when the flag is set.
    pub fn start_task(
        &mut self,
        ctx: &egui::Context,
        kind: JobKind,
        program: &str,
        args: Vec<String>,
        has_input: bool,
        task: impl FnOnce(&AtomicBool) -> Result<String, String> + Send + 'static,
    ) {
        self.spawn_task(ctx, kind, program, args, has_input, move |flag| {
            task(flag).map(JobOutput::Text)
        });
    }
    fn spawn_task(
        &mut self,
        ctx: &egui::Context,
        kind: JobKind,
        program: &str,
        args: Vec<String>,
        has_input: bool,
        task: impl FnOnce(&AtomicBool) -> Result<JobOutput, String> + Send + 'static,
    ) {
        self.cancel(|k| k == kind);
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let display_program = program.to_owned();
        let display_args = args.clone();
        let (flag, ctx) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(task(&flag));
            ctx.request_repaint();
        });
        let started = Instant::now();
        let id = self.push_record(kind, program, args, has_input, started);
        self.jobs.push(Job {
            id,
            kind,
            program: display_program,
            args: display_args,
            has_input,
            started,
            rx,
            cancel,
        });
    }
    /// Like [`Jobs::start_task`] for work answered through the Kubernetes API. `program` and
    /// `args` are the equivalent command, which the history shows; `request` is the HTTP
    /// request line made instead, shown with it.
    pub fn start_api(
        &mut self,
        ctx: &egui::Context,
        kind: JobKind,
        (program, args): (&str, Vec<String>),
        request: String,
        task: impl FnOnce(&AtomicBool) -> Result<JobOutput, String> + Send + 'static,
    ) {
        self.spawn_task(ctx, kind, program, args, false, task);
        if let Some(record) = self.records.last_mut() {
            record.api = Some(request);
        }
    }
    /// Snapshot of every active command, oldest first.
    pub fn active_commands(&self) -> Vec<ActiveCommand> {
        self.jobs
            .iter()
            .map(|job| ActiveCommand {
                kind: job.kind,
                program: job.program.clone(),
                args: job.args.clone(),
                has_input: job.has_input,
                elapsed: job.started.elapsed(),
            })
            .collect()
    }
    pub fn cancel(&mut self, matches: impl Fn(JobKind) -> bool) {
        let cancelled: Vec<u64> = self
            .jobs
            .iter()
            .filter(|job| matches(job.kind))
            .map(|job| job.id)
            .collect();
        for id in cancelled {
            if let Some(record) = self.records.iter_mut().find(|record| record.id == id) {
                if record.status == CommandStatus::Running {
                    record.status = CommandStatus::Cancelled;
                    record.duration = Some(record.started.elapsed());
                }
            }
        }
        self.jobs.retain(|j| !matches(j.kind));
    }
    pub fn cancel_views(&mut self) {
        self.cancel(JobKind::is_view);
    }
    /// Removes and returns every job that has completed.
    pub fn finished(&mut self) -> Vec<(JobKind, Result<JobOutput, String>)> {
        self.sync_live();
        let mut done = Vec::new();
        let mut updates = Vec::new();
        self.jobs.retain(|j| match j.rx.try_recv() {
            Ok(result) => {
                updates.push((j.id, result.is_ok()));
                done.push((j.kind, result));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                updates.push((j.id, false));
                done.push((j.kind, Err("the command stopped unexpectedly".into())));
                false
            }
        });
        for (id, ok) in updates {
            if let Some(record) = self.records.iter_mut().find(|record| record.id == id) {
                record.status = if ok {
                    CommandStatus::Ok
                } else {
                    CommandStatus::Failed
                };
                record.duration = Some(record.started.elapsed());
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wait(jobs: &mut Jobs) -> Vec<(JobKind, Result<JobOutput, String>)> {
        for _ in 0..200 {
            let done = jobs.finished();
            if !done.is_empty() {
                return done;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("job did not finish");
    }
    #[test]
    fn history_keeps_only_the_last_thirty_commands() {
        let (ctx, mut jobs) = (egui::Context::default(), Jobs::default());
        for n in 0..HISTORY_LIMIT + 5 {
            jobs.start(
                &ctx,
                JobKind::Resources,
                "/bin/echo",
                vec![n.to_string()],
                None,
                AwsEnv::default(),
            );
        }
        let kept = jobs.history();
        assert_eq!(kept.len(), HISTORY_LIMIT);
        assert_eq!(kept[0].args, ["5"]);
        assert_eq!(
            kept[HISTORY_LIMIT - 1].args,
            [(HISTORY_LIMIT + 4).to_string()]
        );
    }
    #[test]
    fn newer_job_supersedes_older_of_same_kind() {
        let (ctx, mut jobs) = (egui::Context::default(), Jobs::default());
        jobs.start(
            &ctx,
            JobKind::Resources,
            "/bin/sh",
            vec!["-c".into(), "sleep 5; echo old".into()],
            None,
            AwsEnv::default(),
        );
        jobs.start(
            &ctx,
            JobKind::Resources,
            "/bin/sh",
            vec!["-c".into(), "echo new".into()],
            None,
            AwsEnv::default(),
        );
        let done = wait(&mut jobs);
        assert_eq!(done.len(), 1);
        assert!(matches!(&done[0].1, Ok(JobOutput::Text(text)) if text == "new\n"));
        assert!(!jobs.busy());
    }
    #[test]
    fn history_records_success_failure_and_cancellation() {
        let (ctx, mut jobs) = (egui::Context::default(), Jobs::default());
        jobs.start(
            &ctx,
            JobKind::Resources,
            "/bin/sh",
            vec!["-c".into(), "echo ok".into()],
            None,
            AwsEnv::default(),
        );
        let _ = wait(&mut jobs);
        let done = &jobs.history()[0];
        assert_eq!(done.status, CommandStatus::Ok);
        assert!(done.duration.is_some());

        jobs.start(
            &ctx,
            JobKind::Operation,
            "/bin/sh",
            vec!["-c".into(), "exit 3".into()],
            None,
            AwsEnv::default(),
        );
        let _ = wait(&mut jobs);
        assert_eq!(jobs.history()[1].status, CommandStatus::Failed);

        jobs.start(
            &ctx,
            JobKind::Operation,
            "/bin/sh",
            vec!["-c".into(), "sleep 30".into()],
            None,
            AwsEnv::default(),
        );
        jobs.cancel(|_| true);
        assert_eq!(jobs.history()[2].status, CommandStatus::Cancelled);

        jobs.clear_history();
        assert!(jobs.history().is_empty());
    }
    #[test]
    fn active_commands_describe_the_running_operation() {
        let (ctx, mut jobs) = (egui::Context::default(), Jobs::default());
        jobs.start(
            &ctx,
            JobKind::Operation,
            "/bin/sh",
            vec!["-c".into(), "sleep 30".into()],
            None,
            AwsEnv::default(),
        );
        let active = jobs.active_commands();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].program, "/bin/sh");
        assert_eq!(active[0].args, ["-c", "sleep 30"]);
        assert!(!active[0].has_input);
        assert_eq!(active[0].display(), "/bin/sh -c 'sleep 30'");
        jobs.cancel(|_| true);
    }
    #[test]
    fn view_change_cancels_view_jobs_only() {
        let (ctx, mut jobs) = (egui::Context::default(), Jobs::default());
        jobs.start(
            &ctx,
            JobKind::Resources,
            "/bin/sh",
            vec!["-c".into(), "sleep 5".into()],
            None,
            AwsEnv::default(),
        );
        jobs.start(
            &ctx,
            JobKind::Operation,
            "/bin/sh",
            vec!["-c".into(), "echo done".into()],
            None,
            AwsEnv::default(),
        );
        jobs.start(
            &ctx,
            JobKind::Namespaces,
            "/bin/sh",
            vec!["-c".into(), "sleep 0.2; echo ns".into()],
            None,
            AwsEnv::default(),
        );
        jobs.cancel_views();
        assert!(!jobs.running(JobKind::Resources));
        let mut kinds: Vec<_> = wait(&mut jobs).into_iter().map(|(k, _)| k).collect();
        while jobs.busy() {
            kinds.extend(wait(&mut jobs).into_iter().map(|(k, _)| k));
        }
        assert!(kinds.contains(&JobKind::Operation) && kinds.contains(&JobKind::Namespaces));
    }
    fn status_of(jobs: &mut Jobs, args: &[&str]) -> CommandStatus {
        jobs.finished();
        jobs.history()
            .iter()
            .find(|r| r.args == args)
            .map(|r| r.status)
            .expect("record")
    }
    #[test]
    fn live_records_end_with_how_the_process_ended() {
        let mut jobs = Jobs::default();
        let ended = jobs.track(JobKind::LogFollow, "kubectl", vec!["logs".into()]);
        let stopped = jobs.track(JobKind::PortForward, "kubectl", vec!["port-forward".into()]);
        let failed = jobs.track(JobKind::Shell, "kubectl", vec!["exec".into()]);
        // History only: a long-running forward must not hold back auto-refresh.
        assert!(!jobs.busy());
        assert!(jobs.active_commands().is_empty());
        assert_eq!(status_of(&mut jobs, &["logs"]), CommandStatus::Running);
        ended.end(true);
        failed.end(false);
        drop(stopped);
        assert_eq!(status_of(&mut jobs, &["logs"]), CommandStatus::Ok);
        assert_eq!(
            status_of(&mut jobs, &["port-forward"]),
            CommandStatus::Cancelled
        );
        assert_eq!(status_of(&mut jobs, &["exec"]), CommandStatus::Failed);
        assert!(jobs.history().iter().all(|r| r.duration.is_some()));
        // Dropping after the end keeps the end state.
        drop(ended);
        assert_eq!(status_of(&mut jobs, &["logs"]), CommandStatus::Ok);
        assert_eq!(jobs.history()[0].program, "kubectl");
        assert_eq!(jobs.history()[1].kind, JobKind::PortForward);
    }
    #[test]
    fn live_record_outlives_its_history_entry() {
        let mut jobs = Jobs::default();
        let record = jobs.track(JobKind::Shell, "kubectl", vec!["exec".into()]);
        for n in 0..HISTORY_LIMIT {
            jobs.track(JobKind::Logs, "kubectl", vec![n.to_string()])
                .end(true);
        }
        jobs.finished();
        assert!(jobs.history().iter().all(|r| r.args != ["exec"]));
        drop(record);
        jobs.finished();
        assert!(jobs.live.is_empty());
    }
    #[test]
    fn streams_end_their_history_entry() {
        use crate::backend::Stream;
        let (ctx, mut jobs) = (egui::Context::default(), Jobs::default());
        let words = |s: &[&str]| s.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let mut start = |script: &str| {
            let mut stream = Stream::start(
                "/bin/sh",
                words(&["-c", script]),
                &ctx,
                false,
                &AwsEnv::default(),
            )
            .unwrap();
            stream.track(jobs.track(JobKind::LogFollow, "sh", words(&[script])));
            stream
        };
        let (mut ok, mut failed, killed) = (start("exit 0"), start("exit 3"), start("sleep 30"));
        for _ in 0..200 {
            if !ok.running() && !failed.running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(killed);
        assert_eq!(status_of(&mut jobs, &["exit 0"]), CommandStatus::Ok);
        assert_eq!(status_of(&mut jobs, &["exit 3"]), CommandStatus::Failed);
        assert_eq!(
            status_of(&mut jobs, &["sleep 30"]),
            CommandStatus::Cancelled
        );
    }
}
