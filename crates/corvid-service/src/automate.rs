//! Automate: send a request many times, substituting payloads at `§`-marked
//! positions. Payload sets, position modes, concurrency and a results table.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::replay::Sent;
use crate::{Connection, Error, Result, Service, ServiceEvent};

/// A source of payload strings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PayloadSet {
    List(Vec<String>),
    /// `start..=end` stepping by `step`.
    Numbers { start: i64, end: i64, step: i64 },
    /// One empty payload (useful to probe a single position).
    Null,
    /// Every string of `charset` up to `max_len` (brute force).
    Brute { charset: String, min_len: usize, max_len: usize },
}

impl PayloadSet {
    pub fn values(&self) -> Vec<String> {
        match self {
            PayloadSet::List(v) => v.clone(),
            PayloadSet::Numbers { start, end, step } => {
                let step = if *step == 0 { 1 } else { *step };
                let mut out = Vec::new();
                let mut n = *start;
                while (step > 0 && n <= *end) || (step < 0 && n >= *end) {
                    out.push(n.to_string());
                    if out.len() > 100_000 {
                        break;
                    }
                    n += step;
                }
                out
            }
            PayloadSet::Null => vec![String::new()],
            PayloadSet::Brute { charset, min_len, max_len } => {
                let chars: Vec<char> = charset.chars().collect();
                let mut out = Vec::new();
                for len in *min_len.max(&1)..=*max_len {
                    brute(&chars, len, &mut String::new(), &mut out);
                    if out.len() > 100_000 {
                        break;
                    }
                }
                out
            }
        }
    }
}

fn brute(chars: &[char], len: usize, prefix: &mut String, out: &mut Vec<String>) {
    if out.len() > 100_000 {
        return;
    }
    if len == 0 {
        out.push(prefix.clone());
        return;
    }
    for &c in chars {
        prefix.push(c);
        brute(chars, len - 1, prefix, out);
        prefix.pop();
    }
}

/// How positions are combined.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Mode {
    /// One payload set across all positions, one at a time (Sniper).
    Sniper,
    /// Same payload in every position (Battering ram).
    BatteringRam,
    /// One set per position, in lock-step (Pitchfork).
    Pitchfork,
    /// Every combination across positions (Cluster bomb).
    ClusterBomb,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomateConfig {
    pub name: String,
    pub connection: Connection,
    #[serde(with = "crate::model::b64")]
    pub template: Vec<u8>,
    pub mode: Mode,
    pub payload_sets: Vec<PayloadSet>,
    pub concurrency: usize,
    pub delay_ms: u64,
    #[serde(default)]
    pub retries: u32,
    /// Regex to extract a value from each response (optional).
    #[serde(default)]
    pub extract: Option<String>,
    /// Regex to flag matching responses (optional).
    #[serde(default)]
    pub grep: Option<String>,
}

impl corvid_store::Doc for AutomateConfig {
    const KIND: &'static str = "automate_session";
}

#[derive(Debug, Clone, Default)]
pub struct AutomateEntry {
    pub index: usize,
    pub payloads: Vec<String>,
    pub request_id: Option<i64>,
    pub status: Option<u16>,
    pub length: usize,
    pub roundtrip_ms: i64,
    pub error: Option<String>,
    pub extracted: Option<String>,
    pub grep_match: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AutomateResults {
    pub entries: Vec<AutomateEntry>,
    pub total: usize,
    pub done: usize,
    pub running: bool,
}

#[derive(Default)]
pub struct Runner {
    results: Mutex<BTreeMap<i64, AutomateResults>>,
}

impl Runner {
    pub fn results(&self, session_id: i64) -> Option<AutomateResults> {
        self.results.lock().expect("automate lock").get(&session_id).cloned()
    }
    fn set_total(&self, session_id: i64, total: usize) {
        let mut g = self.results.lock().expect("automate lock");
        g.insert(session_id, AutomateResults { total, running: true, ..Default::default() });
    }
    fn push(&self, session_id: i64, entry: AutomateEntry) {
        let mut g = self.results.lock().expect("automate lock");
        let r = g.entry(session_id).or_default();
        r.done += 1;
        r.entries.push(entry);
    }
    fn finish(&self, session_id: i64) {
        if let Some(r) = self.results.lock().expect("automate lock").get_mut(&session_id) {
            r.running = false;
            r.entries.sort_by_key(|e| e.index);
        }
    }
}

/// `§...§` marked positions; returns (template-without-markers is implicit) the
/// byte ranges, in order. Markers are removed from the produced requests.
fn positions(template: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut starts: Vec<usize> = Vec::new();
    while i < template.len() {
        // `§` is 0xC2 0xA7 in UTF-8.
        if template[i] == 0xc2 && template.get(i + 1) == Some(&0xa7) {
            starts.push(i);
            i += 2;
        } else {
            i += 1;
        }
    }
    let mut k = 0;
    while k + 1 < starts.len() {
        out.push((starts[k], starts[k + 1]));
        k += 2;
    }
    out
}

/// Build a concrete request: strip markers, insert payloads at marked spans.
pub fn render(template: &[u8], payloads: &[String]) -> Vec<u8> {
    let spans = positions(template);
    if spans.is_empty() {
        return template.to_vec();
    }
    let mut out = Vec::with_capacity(template.len());
    let mut cursor = 0;
    for (i, &(start, end)) in spans.iter().enumerate() {
        out.extend_from_slice(&template[cursor..start]);
        if let Some(p) = payloads.get(i) {
            out.extend_from_slice(p.as_bytes());
        }
        cursor = end + 2; // skip the closing marker
    }
    out.extend_from_slice(&template[cursor..]);
    out
}

/// Position count = number of `§...§` pairs.
pub fn position_count(template: &[u8]) -> usize {
    positions(template).len()
}

/// Expand the configuration into the list of payload tuples to send.
pub fn plan(config: &AutomateConfig) -> Vec<Vec<String>> {
    let n = position_count(&config.template).max(1);
    let sets: Vec<Vec<String>> = config.payload_sets.iter().map(|s| s.values()).collect();
    let set = |i: usize| sets.get(i).cloned().unwrap_or_default();
    match config.mode {
        Mode::Sniper => {
            // One set, one position at a time; other positions stay empty.
            let vals = set(0);
            let mut out = Vec::new();
            for pos in 0..n {
                for v in &vals {
                    let mut tuple = vec![String::new(); n];
                    tuple[pos] = v.clone();
                    out.push(tuple);
                }
            }
            out
        }
        Mode::BatteringRam => set(0).into_iter().map(|v| vec![v; n]).collect(),
        Mode::Pitchfork => {
            let len = (0..n).map(|i| set(i).len()).min().unwrap_or(0);
            (0..len).map(|row| (0..n).map(|i| set(i)[row].clone()).collect()).collect()
        }
        Mode::ClusterBomb => {
            let mut out: Vec<Vec<String>> = vec![vec![]];
            for i in 0..n {
                let vals = set(i);
                out = out.iter().flat_map(|prefix| vals.iter().map(move |v| { let mut p = prefix.clone(); p.push(v.clone()); p })).collect();
                if out.len() > 500_000 {
                    break;
                }
            }
            out
        }
    }
}

impl Service {
    pub async fn automate_sessions(&self) -> Result<Vec<corvid_store::Stored<AutomateConfig>>> {
        Ok(self.project().await?.docs().await?)
    }

    pub async fn automate_session(&self, id: i64) -> Result<Option<corvid_store::Stored<AutomateConfig>>> {
        Ok(self.project().await?.doc(id).await?)
    }

    pub async fn create_automate_session(&self, config: AutomateConfig) -> Result<corvid_store::Stored<AutomateConfig>> {
        let s = self.project().await?.insert_doc(&config).await?;
        self.emit(ServiceEvent::AutomateChanged { session_id: s.id });
        Ok(s)
    }

    pub async fn update_automate_session(&self, id: i64, config: AutomateConfig) -> Result<corvid_store::Stored<AutomateConfig>> {
        let s = self.project().await?.update_doc(id, &config).await.map_err(|_| Error::UnknownId(id.to_string()))?;
        self.emit(ServiceEvent::AutomateChanged { session_id: id });
        Ok(s)
    }

    pub async fn delete_automate_session(&self, id: i64) -> Result<bool> {
        let ok = self.project().await?.delete_doc::<AutomateConfig>(id).await?;
        self.emit(ServiceEvent::AutomateChanged { session_id: id });
        Ok(ok)
    }

    /// Start running an automate session in the background. Returns the task id.
    pub async fn start_automate(self: &std::sync::Arc<Self>, session_id: i64) -> Result<i64> {
        let config = self.automate_session(session_id).await?.ok_or_else(|| Error::UnknownId(session_id.to_string()))?.data;
        let tuples = plan(&config);
        self.automate.set_total(session_id, tuples.len());
        let task = self.tasks.start(crate::replay::TaskKind::Automate, config.name.clone(), session_id);
        self.emit(ServiceEvent::TasksChanged);
        self.emit(ServiceEvent::AutomateChanged { session_id });

        let svc = self.clone();
        let extract = config.extract.as_deref().and_then(|r| regex::bytes::Regex::new(r).ok());
        let grep = config.grep.as_deref().and_then(|r| regex::bytes::Regex::new(r).ok());
        let handle = tokio::spawn(async move {
            let settings = crate::ReplaySettings { update_content_length: true, connection_close: true, follow_redirects: false };
            let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(config.concurrency.clamp(1, 64)));
            let mut joins = Vec::new();
            for (index, payloads) in tuples.into_iter().enumerate() {
                let permit = sem.clone().acquire_owned().await.expect("semaphore open");
                let svc = svc.clone();
                let raw = render(&config.template, &payloads);
                let conn = config.connection.clone();
                let settings = settings.clone();
                let extract = extract.clone();
                let grep = grep.clone();
                let delay = config.delay_ms;
                let retries = config.retries;
                joins.push(tokio::spawn(async move {
                    let _permit = permit;
                    if delay > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    }
                    let mut sent = send_with_retries(&svc, &conn, raw, &settings, retries).await;
                    let entry = build_entry(index, payloads, &mut sent, extract.as_ref(), grep.as_ref());
                    svc.automate.push(session_id, entry);
                    svc.emit(ServiceEvent::AutomateResult { session_id, task_id: 0 });
                }));
            }
            for j in joins {
                let _ = j.await;
            }
            svc.automate.finish(session_id);
            svc.tasks.finish(task.id);
            svc.emit(ServiceEvent::TasksChanged);
            svc.emit(ServiceEvent::AutomateChanged { session_id });
        });
        self.tasks.attach(task.id, handle.abort_handle());
        Ok(task.id)
    }
}

async fn send_with_retries(svc: &Service, conn: &Connection, raw: Vec<u8>, settings: &crate::ReplaySettings, retries: u32) -> Result<Sent> {
    let mut last = svc.send_raw(conn, raw.clone(), corvid_core::Source::Automate, settings).await;
    let mut tries = 0;
    while tries < retries {
        match &last {
            Ok(s) if s.error.is_none() => break,
            _ => {}
        }
        tries += 1;
        last = svc.send_raw(conn, raw.clone(), corvid_core::Source::Automate, settings).await;
    }
    last
}

fn build_entry(index: usize, payloads: Vec<String>, sent: &mut Result<Sent>, extract: Option<&regex::bytes::Regex>, grep: Option<&regex::bytes::Regex>) -> AutomateEntry {
    match sent {
        Ok(s) => {
            let body = s.response.as_deref().unwrap_or_default();
            AutomateEntry {
                index,
                payloads,
                request_id: s.request_id,
                status: s.status,
                length: body.len(),
                roundtrip_ms: s.roundtrip_ms,
                error: s.error.clone(),
                extracted: extract.and_then(|re| re.captures(body)).and_then(|c| c.get(c.len() - 1).or_else(|| c.get(0))).map(|m| String::from_utf8_lossy(m.as_bytes()).into_owned()),
                grep_match: grep.is_some_and(|re| re.is_match(body)),
            }
        }
        Err(e) => AutomateEntry { index, payloads, error: Some(e.to_string()), ..Default::default() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_rendering() {
        let tpl = "GET /\u{a7}X\u{a7}?q=\u{a7}Y\u{a7} HTTP/1.1".as_bytes();
        assert_eq!(position_count(tpl), 2);
        assert_eq!(render(tpl, &["a".into(), "b".into()]), b"GET /a?q=b HTTP/1.1");
    }

    #[test]
    fn modes() {
        let tpl = "\u{a7}A\u{a7}-\u{a7}B\u{a7}".as_bytes();
        let base = |mode, sets| AutomateConfig {
            name: "t".into(),
            connection: Connection::default(),
            template: tpl.to_vec(),
            mode,
            payload_sets: sets,
            concurrency: 1,
            delay_ms: 0,
            retries: 0,
            extract: None,
            grep: None,
        };
        let a = PayloadSet::List(vec!["1".into(), "2".into()]);
        let b = PayloadSet::List(vec!["x".into(), "y".into()]);
        assert_eq!(plan(&base(Mode::ClusterBomb, vec![a.clone(), b.clone()])).len(), 4);
        assert_eq!(plan(&base(Mode::Pitchfork, vec![a.clone(), b.clone()])).len(), 2);
        assert_eq!(plan(&base(Mode::BatteringRam, vec![a.clone()]))[0], vec!["1".to_string(), "1".to_string()]);
        assert_eq!(plan(&base(Mode::Sniper, vec![a])).len(), 4); // 2 payloads × 2 positions
        assert_eq!(PayloadSet::Numbers { start: 1, end: 5, step: 2 }.values(), vec!["1", "3", "5"]);
    }
}
