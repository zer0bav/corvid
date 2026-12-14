//! Workflows: an ordered chain of pure-Rust transform nodes. Convert workflows
//! run on a blob and return a blob. A small one-step-per-line DSL edits them:
//!
//! ```text
//! decode base64
//! regex (\d+) => [$1]
//! replace foo => bar
//! prefix >>>
//! suffix <<<
//! encode url
//! ```
//!
//! Active workflows run the same chain against a stored request. The transform
//! steps rewrite the raw request; four more nodes do the active work:
//!
//! ```text
//! header X-Probe: 1        # set or add a request header
//! send                     # send it to the original target
//! expect-not ^HTTP/1.1 403 # stop unless the response does NOT match
//! expect (?i)sql syntax    # stop unless the response matches
//! finding SQL error leak   # report a finding on the request just sent
//! ```
//!
//! Passive workflows run on every captured response while enabled. They may use
//! `expect`, `expect-not` and `finding` (matching the response), but never `send`.

use corvid_store::{NewFinding, Stored};
use serde::Serialize;
use std::sync::Arc;

use crate::decoder::{self, Codec};
use crate::model::{Workflow, WorkflowKind, WorkflowOp};
use crate::{Error, Result, Service, ServiceEvent};

/// Apply one transform step to the running buffer.
fn apply(op: &WorkflowOp, input: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
    match op {
        WorkflowOp::SetHeader { name, value } => {
            Ok(corvid_core::http::set_header(&input, name, value))
        }
        WorkflowOp::Send | WorkflowOp::Expect { .. } | WorkflowOp::Finding { .. } => {
            Err("only valid in an active workflow".into())
        }
        WorkflowOp::Decode(c) => decoder::decode(*c, &input),
        WorkflowOp::Encode(c) => decoder::encode(*c, &input),
        WorkflowOp::Prefix(p) => Ok([p.as_bytes(), &input].concat()),
        WorkflowOp::Suffix(s) => Ok([&input, s.as_bytes()].concat()),
        WorkflowOp::Replace {
            find,
            replace,
            regex,
        } => {
            let text = String::from_utf8_lossy(&input);
            if *regex {
                let re = regex::Regex::new(find).map_err(|e| format!("bad regex: {e}"))?;
                Ok(re
                    .replace_all(&text, replace.as_str())
                    .into_owned()
                    .into_bytes())
            } else {
                Ok(text.replace(find.as_str(), replace).into_bytes())
            }
        }
    }
}

/// Run a convert workflow's chain over `input`.
pub fn run_convert(steps: &[WorkflowOp], input: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let mut buf = input.to_vec();
    for (i, op) in steps.iter().enumerate() {
        if op.is_active_only() {
            return Err(format!("step {}: only valid in an active workflow", i + 1));
        }
        buf = apply(op, buf).map_err(|e| format!("step {}: {e}", i + 1))?;
    }
    Ok(buf)
}

/// Parse the one-step-per-line DSL into ops. Blank lines and `#` comments are ignored.
pub fn parse_steps(text: &str) -> std::result::Result<Vec<WorkflowOp>, String> {
    let mut out = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let err = |m: String| format!("line {}: {m}", n + 1);
        let (verb, rest) = line
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a, b.trim()))
            .unwrap_or((line, ""));
        let op = match verb.to_ascii_lowercase().as_str() {
            "decode" => WorkflowOp::Decode(
                Codec::from_slug(rest).ok_or_else(|| err(format!("unknown codec {rest:?}")))?,
            ),
            "encode" => WorkflowOp::Encode(
                Codec::from_slug(rest).ok_or_else(|| err(format!("unknown codec {rest:?}")))?,
            ),
            "prefix" => WorkflowOp::Prefix(rest.to_string()),
            "suffix" => WorkflowOp::Suffix(rest.to_string()),
            "replace" | "regex" => {
                let (find, replace) = rest
                    .split_once("=>")
                    .ok_or_else(|| err("expected `find => replace`".into()))?;
                WorkflowOp::Replace {
                    find: find.trim().to_string(),
                    replace: replace.trim().to_string(),
                    regex: verb.eq_ignore_ascii_case("regex"),
                }
            }
            "header" => {
                let (name, value) = rest
                    .split_once(':')
                    .ok_or_else(|| err("expected `header Name: value`".into()))?;
                let name = name.trim();
                if name.is_empty() || name.contains(char::is_whitespace) {
                    return Err(err(format!("bad header name {name:?}")));
                }
                WorkflowOp::SetHeader {
                    name: name.to_string(),
                    value: value.trim().to_string(),
                }
            }
            "send" if rest.is_empty() => WorkflowOp::Send,
            "send" => return Err(err("`send` takes no arguments".into())),
            "expect" | "expect-not" => {
                if rest.is_empty() {
                    return Err(err("expected a regex".into()));
                }
                regex::bytes::Regex::new(rest).map_err(|e| err(format!("bad regex: {e}")))?;
                WorkflowOp::Expect {
                    pattern: rest.to_string(),
                    negate: verb.eq_ignore_ascii_case("expect-not"),
                }
            }
            "finding" if !rest.is_empty() => WorkflowOp::Finding {
                title: rest.to_string(),
            },
            "finding" => return Err(err("expected a finding title".into())),
            other => return Err(err(format!("unknown step {other:?}"))),
        };
        out.push(op);
    }
    Ok(out)
}

/// Render ops back into the DSL (for the editor).
pub fn steps_to_text(steps: &[WorkflowOp]) -> String {
    steps
        .iter()
        .map(|op| match op {
            WorkflowOp::Decode(c) => format!("decode {}", c.slug()),
            WorkflowOp::Encode(c) => format!("encode {}", c.slug()),
            WorkflowOp::Prefix(p) => format!("prefix {p}"),
            WorkflowOp::Suffix(s) => format!("suffix {s}"),
            WorkflowOp::Replace {
                find,
                replace,
                regex,
            } => {
                format!(
                    "{} {find} => {replace}",
                    if *regex { "regex" } else { "replace" }
                )
            }
            WorkflowOp::SetHeader { name, value } => format!("header {name}: {value}"),
            WorkflowOp::Send => "send".into(),
            WorkflowOp::Expect { pattern, negate } => format!(
                "{} {pattern}",
                if *negate { "expect-not" } else { "expect" }
            ),
            WorkflowOp::Finding { title } => format!("finding {title}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Check that a chain fits its kind: convert workflows only transform, passive
/// workflows may match and report but not send.
pub fn validate(kind: WorkflowKind, steps: &[WorkflowOp]) -> std::result::Result<(), String> {
    match kind {
        WorkflowKind::Active => Ok(()),
        WorkflowKind::Passive => match steps.iter().position(|op| matches!(op, WorkflowOp::Send)) {
            Some(i) => Err(format!("step {}: a passive workflow cannot send", i + 1)),
            None => Ok(()),
        },
        _ => match steps.iter().position(WorkflowOp::is_active_only) {
            Some(i) => Err(format!("step {}: only valid in an active workflow", i + 1)),
            None => Ok(()),
        },
    }
}

/// Run a passive chain over one captured exchange. Returns the finding titles it raised.
pub fn run_passive(
    steps: &[WorkflowOp],
    request: &[u8],
    response: &[u8],
) -> std::result::Result<Vec<String>, String> {
    let mut run = ActiveRun::new(request.to_vec(), None);
    run.response = Some(response.to_vec());
    let mut titles = Vec::new();
    for (i, op) in steps.iter().enumerate() {
        match run.step(i, op)? {
            Action::Next => {}
            Action::Stop => break,
            Action::Finding { title, .. } => titles.push(title),
            Action::Send(_) => {
                return Err(format!("step {}: a passive workflow cannot send", i + 1))
            }
        }
    }
    Ok(titles)
}

/// What the driver must do after a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Pure step applied; go on.
    Next,
    /// Send this raw request to the run's target, then call [`ActiveRun::on_sent`].
    Send(Vec<u8>),
    /// Report a finding on this request (`None` when nothing was stored yet).
    Finding {
        request_id: Option<i64>,
        title: String,
    },
    /// The chain ends here (an `expect` did not hold, or a send failed).
    Stop,
}

/// Running state of one active workflow execution. Pure: the driver performs the I/O.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ActiveRun {
    /// The request as rewritten so far.
    #[serde(skip)]
    pub request: Vec<u8>,
    /// Latest stored request (the source one until the first `send`).
    pub request_id: Option<i64>,
    /// Latest response, once a `send` produced one.
    #[serde(skip)]
    pub response: Option<Vec<u8>>,
    pub sends: usize,
    pub findings: usize,
    /// Human-readable trace, one line per step.
    pub log: Vec<String>,
    /// Why the chain stopped early, if it did.
    pub stopped: Option<String>,
}

impl ActiveRun {
    pub fn new(request: Vec<u8>, request_id: Option<i64>) -> Self {
        ActiveRun {
            request,
            request_id,
            ..Default::default()
        }
    }

    /// Run step `i` (0-based) of the chain.
    pub fn step(&mut self, i: usize, op: &WorkflowOp) -> std::result::Result<Action, String> {
        let n = i + 1;
        match op {
            WorkflowOp::Send => Ok(Action::Send(self.request.clone())),
            WorkflowOp::Expect { pattern, negate } => {
                let re = regex::bytes::Regex::new(pattern)
                    .map_err(|e| format!("step {n}: bad regex: {e}"))?;
                let (subject, what) = match &self.response {
                    Some(r) => (r.as_slice(), "response"),
                    None => (self.request.as_slice(), "request"),
                };
                let hit = re.is_match(subject);
                if hit != *negate {
                    self.log.push(format!(
                        "{n}. expect{}: {what} {}",
                        if *negate { "-not" } else { "" },
                        if hit { "matches" } else { "does not match" }
                    ));
                    Ok(Action::Next)
                } else {
                    let why = format!(
                        "{n}. expect{} {pattern:?}: {what} {}",
                        if *negate { "-not" } else { "" },
                        if hit { "matches" } else { "does not match" }
                    );
                    self.log.push(format!("{why}, stopping"));
                    self.stopped = Some(why);
                    Ok(Action::Stop)
                }
            }
            WorkflowOp::Finding { title } => {
                self.findings += 1;
                self.log.push(format!("{n}. finding {title:?}"));
                Ok(Action::Finding {
                    request_id: self.request_id,
                    title: title.clone(),
                })
            }
            op => {
                let req = std::mem::take(&mut self.request);
                self.request = apply(op, req).map_err(|e| format!("step {n}: {e}"))?;
                self.log
                    .push(format!("{n}. {}", steps_to_text(std::slice::from_ref(op))));
                Ok(Action::Next)
            }
        }
    }

    /// Record the outcome of an [`Action::Send`] for step `i`. Returns false when the chain must stop.
    pub fn on_sent(
        &mut self,
        i: usize,
        request_id: Option<i64>,
        response: Option<Vec<u8>>,
        error: Option<String>,
    ) -> bool {
        let n = i + 1;
        self.sends += 1;
        if request_id.is_some() {
            self.request_id = request_id;
        }
        if let Some(e) = error {
            let why = format!("{n}. send failed: {e}");
            self.log.push(why.clone());
            self.stopped = Some(why);
            self.response = None;
            return false;
        }
        let status = response
            .as_deref()
            .and_then(corvid_core::http::parse_head)
            .map(|h| h.status());
        self.log.push(format!(
            "{n}. send -> {}",
            status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "no response".into())
        ));
        self.response = response;
        true
    }
}

/// The record of one finished active run, kept in memory for the UI.
#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub task_id: i64,
    pub workflow_id: i64,
    pub workflow_name: String,
    pub source_request_id: i64,
    pub started_at: i64,
    pub finished_at: i64,
    #[serde(flatten)]
    pub run: ActiveRun,
    /// A hard error (bad step, storage failure), as opposed to an early stop.
    pub error: Option<String>,
}

/// Most recent active runs, newest last.
#[derive(Default)]
pub struct Runs(std::sync::Mutex<std::collections::VecDeque<RunReport>>);

impl Runs {
    const KEEP: usize = 100;
    fn push(&self, r: RunReport) {
        let mut g = self.0.lock().expect("runs lock");
        if g.len() == Self::KEEP {
            g.pop_front();
        }
        g.push_back(r);
    }
    pub fn list(&self, workflow_id: Option<i64>) -> Vec<RunReport> {
        self.0
            .lock()
            .expect("runs lock")
            .iter()
            .filter(|r| workflow_id.is_none_or(|w| r.workflow_id == w))
            .cloned()
            .collect()
    }
}

impl Service {
    pub async fn workflows(&self) -> Result<Vec<Stored<Workflow>>> {
        Ok(self.project().await?.docs().await?)
    }

    pub async fn workflow(&self, id: i64) -> Result<Option<Stored<Workflow>>> {
        Ok(self.project().await?.doc(id).await?)
    }

    pub async fn save_workflow(&self, id: Option<i64>, wf: Workflow) -> Result<Stored<Workflow>> {
        validate(wf.kind, &wf.steps).map_err(Error::Invalid)?;
        let p = self.project().await?;
        let out = match id {
            Some(id) => p.update_doc(id, &wf).await.map_err(|e| match e {
                corvid_store::Error::NotFound => Error::UnknownId(id.to_string()),
                e => Error::from(e),
            })?,
            None => p.insert_doc(&wf).await?,
        };
        self.emit(ServiceEvent::WorkflowsChanged);
        Ok(out)
    }

    pub async fn toggle_workflow(&self, id: i64, enabled: bool) -> Result<Stored<Workflow>> {
        let mut wf = self
            .workflow(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?;
        wf.data.enabled = enabled;
        self.save_workflow(Some(id), wf.data).await
    }

    pub async fn delete_workflow(&self, id: i64) -> Result<bool> {
        let ok = self.project().await?.delete_doc::<Workflow>(id).await?;
        self.emit(ServiceEvent::WorkflowsChanged);
        Ok(ok)
    }

    /// Run a stored convert workflow by id.
    pub async fn run_convert_workflow(
        &self,
        id: i64,
        input: &[u8],
    ) -> Result<std::result::Result<Vec<u8>, String>> {
        let wf = self
            .workflow(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?;
        if wf.data.kind != WorkflowKind::Convert {
            return Ok(Err("not a convert workflow".into()));
        }
        Ok(run_convert(&wf.data.steps, input))
    }

    /// Start a stored active workflow against a stored request, in the background.
    /// `Ok(Err(_))` is a user error (wrong kind); the returned id is the task id.
    pub async fn run_active_workflow(
        self: &Arc<Self>,
        id: i64,
        request_id: i64,
    ) -> Result<std::result::Result<i64, String>> {
        let wf = self
            .workflow(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?;
        if wf.data.kind != WorkflowKind::Active {
            return Ok(Err("not an active workflow".into()));
        }
        let p = self.project().await?;
        let row = p
            .request(request_id)
            .await?
            .ok_or_else(|| Error::UnknownId(request_id.to_string()))?;
        let raw = p.raw(row.raw_id).await?;
        let conn = crate::Connection {
            host: row.host,
            port: row.port as u16,
            is_tls: row.is_tls,
            sni: None,
        };

        let task = self
            .tasks
            .start(crate::replay::TaskKind::Workflow, wf.data.name.clone(), id);
        self.emit(ServiceEvent::TasksChanged);
        let svc = self.clone();
        let task_id = task.id;
        let handle = tokio::spawn(async move {
            let started_at = crate::now_ms();
            let mut run = ActiveRun::new(raw, Some(request_id));
            let error = svc
                .drive_active(&wf, &conn, request_id, &mut run)
                .await
                .err();
            if let Some(e) = &error {
                tracing::warn!(workflow = wf.id, "active workflow failed: {e}");
            }
            svc.workflow_runs.push(RunReport {
                task_id,
                workflow_id: wf.id,
                workflow_name: wf.data.name.clone(),
                source_request_id: request_id,
                started_at,
                finished_at: crate::now_ms(),
                run,
                error,
            });
            svc.tasks.finish(task_id);
            svc.emit(ServiceEvent::TasksChanged);
            svc.emit(ServiceEvent::WorkflowRunFinished {
                workflow_id: wf.id,
                task_id,
            });
        });
        self.tasks.attach(task_id, handle.abort_handle());
        Ok(Ok(task_id))
    }

    /// Execute the chain, doing the I/O each step asks for.
    async fn drive_active(
        &self,
        wf: &Stored<Workflow>,
        conn: &crate::Connection,
        source_request_id: i64,
        run: &mut ActiveRun,
    ) -> std::result::Result<(), String> {
        let settings = crate::ReplaySettings {
            update_content_length: true,
            connection_close: true,
            follow_redirects: false,
        };
        for (i, op) in wf.data.steps.iter().enumerate() {
            match run.step(i, op)? {
                Action::Next => {}
                Action::Stop => break,
                Action::Send(raw) => {
                    let sent = self
                        .send_raw(conn, raw, corvid_core::Source::Workflow, &settings)
                        .await
                        .map_err(|e| format!("step {}: {e}", i + 1))?;
                    if !run.on_sent(i, sent.request_id, sent.response, sent.error) {
                        break;
                    }
                }
                Action::Finding { request_id, title } => {
                    let Some(request_id) = request_id else {
                        continue;
                    };
                    let description = format!(
                        "Reported by active workflow \"{}\" (step {}).\n\n{}",
                        wf.data.name,
                        i + 1,
                        run.log.join("\n")
                    );
                    let created = self
                        .create_finding(NewFinding {
                            request_id,
                            title,
                            description: Some(description),
                            reporter: wf.data.name.clone(),
                            // Keyed on the source request, so re-running a workflow on the same
                            // request does not report the same issue again.
                            dedupe_key: Some(format!(
                                "workflow:{}:{}:{}",
                                wf.id, source_request_id, i
                            )),
                        })
                        .await
                        .map_err(|e| format!("step {}: {e}", i + 1))?;
                    if created.is_none() {
                        run.findings -= 1;
                        if let Some(last) = run.log.last_mut() {
                            last.push_str(" (already reported)");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Recent active-workflow runs, optionally for one workflow.
    /// Run every enabled passive workflow on a captured exchange and store its findings.
    pub(crate) async fn run_passive_workflows(&self, request_id: i64) -> Result<()> {
        let p = self.project().await?;
        let flows: Vec<Stored<Workflow>> = p
            .docs::<Workflow>()
            .await?
            .into_iter()
            .filter(|w| w.data.enabled && w.data.kind == WorkflowKind::Passive)
            .collect();
        if flows.is_empty() {
            return Ok(());
        }
        let Some(row) = p.request(request_id).await? else {
            return Ok(());
        };
        let Some(resp_row) = &row.response else {
            return Ok(());
        };
        let req = p.raw(row.raw_id).await?;
        let resp = p.raw(resp_row.raw_id).await?;
        let mut created = false;
        for wf in flows {
            let titles = match run_passive(&wf.data.steps, &req, &resp) {
                Ok(t) => t,
                Err(e) => {
                    tracing::debug!(workflow = wf.id, error = %e, "passive workflow failed");
                    continue;
                }
            };
            for title in titles {
                let f = NewFinding {
                    request_id,
                    description: Some(format!(
                        "Raised by the passive workflow \"{}\".",
                        wf.data.name
                    )),
                    reporter: format!("Workflow: {}", wf.data.name),
                    dedupe_key: Some(format!("wf{}:{}:{}:{}", wf.id, row.host, row.path, title)),
                    title,
                };
                created |= p.insert_finding(&f).await?.is_some();
            }
        }
        if created {
            self.emit(ServiceEvent::FindingsChanged);
        }
        Ok(())
    }

    pub fn workflow_runs(&self, workflow_id: Option<i64>) -> Vec<RunReport> {
        self.workflow_runs.list(workflow_id)
    }
}

#[cfg(test)]
mod tests {
    use crate::decoder::Codec;
    use crate::model::WorkflowKind;
    use crate::model::WorkflowOp;
    use crate::workflow::{
        parse_steps, run_convert, run_passive, steps_to_text, validate, Action, ActiveRun,
    };

    type Driven = (ActiveRun, Vec<Vec<u8>>, Vec<(Option<i64>, String)>);

    /// Drive a chain with a fake sender that answers every send with `resp`.
    fn drive(dsl: &str, resp: &[u8]) -> Driven {
        let steps = parse_steps(dsl).unwrap();
        let mut run = ActiveRun::new(b"GET /a HTTP/1.1\r\nHost: t\r\n\r\n".to_vec(), Some(1));
        let (mut sent, mut found) = (Vec::new(), Vec::new());
        for (i, op) in steps.iter().enumerate() {
            match run.step(i, op).unwrap() {
                Action::Next => {}
                Action::Stop => break,
                Action::Send(raw) => {
                    sent.push(raw);
                    run.on_sent(i, Some(10 + sent.len() as i64), Some(resp.to_vec()), None);
                }
                Action::Finding { request_id, title } => found.push((request_id, title)),
            }
        }
        (run, sent, found)
    }

    #[test]
    fn passive_chain_matches_and_reports_without_sending() {
        let steps = parse_steps("expect (?i)stack trace\nfinding Stack trace leak").unwrap();
        assert!(validate(WorkflowKind::Passive, &steps).is_ok());
        let req = b"GET / HTTP/1.1\r\nHost: t\r\n\r\n";
        assert_eq!(
            run_passive(&steps, req, b"HTTP/1.1 500 X\r\n\r\nStack Trace: at foo").unwrap(),
            ["Stack trace leak"]
        );
        assert!(run_passive(&steps, req, b"HTTP/1.1 200 OK\r\n\r\nfine")
            .unwrap()
            .is_empty());
        let sending = parse_steps("send\nfinding X").unwrap();
        assert!(validate(WorkflowKind::Passive, &sending)
            .unwrap_err()
            .contains("cannot send"));
    }

    #[test]
    fn active_chain_rewrites_sends_and_reports() {
        let dsl = "replace /a => /b\nheader X-Probe: 1\nsend\nexpect SQL\nfinding Leak";
        let (run, sent, found) = drive(dsl, b"HTTP/1.1 500 Oops\r\n\r\nSQL syntax error");
        assert_eq!(sent.len(), 1);
        let req = String::from_utf8(sent[0].clone()).unwrap();
        assert!(req.starts_with("GET /b HTTP/1.1"), "{req}");
        assert!(req.contains("X-Probe: 1"), "{req}");
        // The finding lands on the request the send stored, not the source.
        assert_eq!(found, vec![(Some(11), "Leak".to_string())]);
        assert_eq!(run.stopped, None);
        assert!(
            run.log.iter().any(|l| l == "3. send -> 500"),
            "{:?}",
            run.log
        );
    }

    #[test]
    fn failed_expect_stops_before_finding() {
        let (run, sent, found) = drive(
            "send\nexpect-not ^HTTP/1.1 200\nfinding Nope",
            b"HTTP/1.1 200 OK\r\n\r\nfine",
        );
        assert_eq!(sent.len(), 1);
        assert!(found.is_empty());
        assert!(run.stopped.unwrap().contains("expect-not"));
    }

    #[test]
    fn failed_send_stops() {
        let steps = parse_steps("send\nfinding X").unwrap();
        let mut run = ActiveRun::new(b"GET / HTTP/1.1\r\n\r\n".to_vec(), Some(1));
        assert!(matches!(run.step(0, &steps[0]).unwrap(), Action::Send(_)));
        assert!(!run.on_sent(0, Some(2), None, Some("refused".into())));
        assert!(run.stopped.unwrap().contains("refused"));
    }

    #[test]
    fn active_nodes_rejected_outside_active() {
        let steps = parse_steps("prefix x\nsend").unwrap();
        assert!(validate(WorkflowKind::Convert, &steps)
            .unwrap_err()
            .contains("step 2"));
        assert!(validate(WorkflowKind::Active, &steps).is_ok());
        assert!(run_convert(&steps, b"y").is_err());
        assert!(parse_steps("expect (").unwrap_err().contains("bad regex"));
        assert!(parse_steps("header nocolon").is_err());
        let all = parse_steps("header A: b\nsend\nexpect x\nexpect-not y\nfinding T").unwrap();
        assert_eq!(parse_steps(&steps_to_text(&all)).unwrap(), all);
    }

    #[test]
    fn chain_runs_in_order() {
        let steps = vec![
            WorkflowOp::Prefix("x".into()),
            WorkflowOp::Encode(Codec::Base64),
        ];
        // "hi" -> "xhi" -> base64("xhi")
        assert_eq!(run_convert(&steps, b"hi").unwrap(), b"eGhp".to_vec());
    }

    #[test]
    fn dsl_round_trip_and_eval() {
        let text = "decode base64\nregex (\\d+) => [$1]\nsuffix !";
        let steps = parse_steps(text).unwrap();
        assert_eq!(steps.len(), 3);
        // base64("a12b") = "YTEyYg==" -> "a12b" -> "a[12]b" -> "a[12]b!"
        let out = run_convert(&steps, b"YTEyYg==").unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "a[12]b!");
        // Re-rendering parses back to the same ops.
        assert_eq!(parse_steps(&steps_to_text(&steps)).unwrap(), steps);
    }

    #[test]
    fn errors_point_at_the_line() {
        assert!(parse_steps("decode nope").unwrap_err().contains("line 1"));
        assert!(parse_steps("encode base64\nreplace nofatarrow")
            .unwrap_err()
            .contains("line 2"));
    }
}
