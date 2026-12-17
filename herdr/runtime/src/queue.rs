//! T7: Rust port of `hud.py --current-task` (TUI queue observation).
//!
//! Same input (scope JSON) and output contract as the Python adapter. `hud.py` stays the
//! comparison baseline and the rollback target (`view.json` `task.engine = "python"`).
use super::{rpc, run};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RESPONSE_LIMIT: usize = 1_048_576;
const COMPANY_QUEUE_API_VERSION: &str = "company-queue/v1";
const QUEUE_API_VERSION: &str = "queue/v1";
const COMMON_STAGE_LABELS: [(&str, &str); 8] = [
    ("intake", "접수"), ("plan", "계획"), ("test_design", "설계"), ("implement", "구현"),
    ("local_verify", "검증"), ("report", "보고"), ("deploy", "배포"), ("requester_confirm", "확인"),
];
const LEGACY_STAGE_PREFIX: [&str; 5] = ["intake", "requirements", "plan", "test_design", "implement"];
const LEGACY_DEPLOY_TAIL: [&str; 5] = ["local_verify", "deploy_prepare", "deploy", "request_review", "requester_confirm"];

/// Python exception classes collapse to two outcomes: ScopeError → `unconnected`, anything
/// else handled by `__main__` → `failed` with the Python-like `error_type` name.
#[derive(Debug, PartialEq)]
pub(crate) enum QErr {
    Scope(String),
    Other(String),
}

type QResult<T> = std::result::Result<T, QErr>;

fn other(kind: &str) -> QErr {
    QErr::Other(kind.to_owned())
}

fn io_name(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "FileNotFoundError",
        io::ErrorKind::PermissionDenied => "PermissionError",
        io::ErrorKind::ConnectionRefused => "ConnectionRefusedError",
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "TimeoutError",
        _ => "OSError",
    }
}

fn classify(error: Box<dyn std::error::Error>) -> QErr {
    if let Some(error) = error.downcast_ref::<io::Error>() {
        return other(io_name(error));
    }
    if error.is::<serde_json::Error>() {
        return other("JSONDecodeError");
    }
    if error.is::<env::VarError>() {
        return other("KeyError");
    }
    other("ValueError")
}

/// Python `mapping[key]`: KeyError when missing, TypeError when not a mapping.
fn req<'a>(value: &'a Value, key: &str) -> QResult<&'a Value> {
    match value.as_object() {
        Some(map) => map.get(key).ok_or_else(|| other("KeyError")),
        None => Err(other("TypeError")),
    }
}

fn has(value: &Value, key: &str) -> bool {
    value.as_object().is_some_and(|map| map.contains_key(key))
}

fn is_int(value: &Value) -> bool {
    value.is_i64() || value.is_u64()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str.isspace` (adds the \x1c-\x1f separators to Unicode White_Space).
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn rpc_pane(method: &str, pane_id: &Value, key: &str) -> QResult<Value> {
    let result = rpc(method, json!({"pane_id": pane_id})).map_err(classify)?;
    Ok(req(&result, key)?.clone())
}

fn socket_path() -> QResult<PathBuf> {
    env::var_os("HERDR_SOCKET_PATH").map(PathBuf::from).ok_or_else(|| other("KeyError"))
}

fn inode(path: &Path) -> QResult<u64> {
    fs::metadata(path).map(|meta| meta.ino()).map_err(|error| other(io_name(&error)))
}

fn current_pid() -> u64 {
    u64::from(std::process::id())
}

// ---------------------------------------------------------------- subprocess

struct Output {
    success: bool,
    stdout: Vec<u8>,
    stdout_len: usize,
    stderr: Vec<u8>,
}

fn drain(mut source: impl Read + Send + 'static, keep: usize) -> std::sync::mpsc::Receiver<(Vec<u8>, usize)> {
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut total = 0usize;
        let mut chunk = [0u8; 65536];
        while let Ok(read) = source.read(&mut chunk) {
            if read == 0 { break; }
            total += read;
            let room = keep.saturating_sub(kept.len());
            kept.extend_from_slice(&chunk[..read.min(room)]);
        }
        let _ = sender.send((kept, total));
    });
    receiver
}

/// `subprocess.run(..., capture_output=True, timeout=...)`: reads both pipes completely,
/// kills on deadline (`TimeoutExpired`) and leaves the exit check to the caller.
fn exec(program: &Path, args: &[String], cwd: Option<&Path>, timeout: Duration) -> QResult<Output> {
    let start = Instant::now();
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(cwd) = cwd { command.current_dir(cwd); }
    let mut child = command.spawn().map_err(|error| other(io_name(&error)))?;
    let stdout = drain(child.stdout.take().ok_or_else(|| other("OSError"))?, RESPONSE_LIMIT + 1);
    let stderr = drain(child.stderr.take().ok_or_else(|| other("OSError"))?, 65536);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => return Err(other(io_name(&error))),
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(other("TimeoutExpired"));
        }
        thread::sleep(Duration::from_millis(2));
    };
    let wait = |receiver: std::sync::mpsc::Receiver<(Vec<u8>, usize)>| {
        receiver.recv_timeout(timeout.saturating_sub(start.elapsed()).max(Duration::from_millis(1)))
            .map_err(|_| other("TimeoutExpired"))
    };
    let (stdout, stdout_len) = wait(stdout)?;
    let (stderr, _) = wait(stderr)?;
    Ok(Output { success: status.success(), stdout, stdout_len, stderr })
}

fn ps(args: &[&str]) -> QResult<String> {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let output = exec(Path::new("ps"), &args, None, Duration::from_millis(300))?;
    if !output.success { return Err(other("CalledProcessError")); }
    let text = String::from_utf8(output.stdout).map_err(|_| other("UnicodeDecodeError"))?;
    Ok(text.trim_matches(py_space).to_owned())
}

fn number_text(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string())
}

// ---------------------------------------------------------------- scope

struct Context {
    socket: PathBuf,
    generation: u64,
    view: Value,
    parent: Value,
    harness: String,
    native: String,
    pid: Value,
    stamp: String,
}

enum Bound {
    Unbound,
    Bound(Box<Context>),
}

/// `official_ref` + `identity`: official native reference and unique foreground CLI in the
/// pane's process ancestry.
fn identity(pane: &Value) -> QResult<(String, String, Value, String)> {
    let reference = if truthy(&pane["agent_session"]) { &pane["agent_session"] } else { &Value::Null };
    if !reference.is_null() && !reference.is_object() {
        return Err(other("AttributeError"));
    }
    let harness = pane["agent"].as_str().unwrap_or_default();
    if !matches!(pane["agent"].as_str(), Some("codex" | "claude"))
        || reference["agent"] != pane["agent"] || reference["kind"] != "id" {
        return Err(other("ValueError"));
    }
    let native = match reference.get("value") {
        None => "",
        Some(value) => value.as_str().ok_or_else(|| other("TypeError"))?,
    };
    let uuid = Regex::new(r"^[0-9a-fA-F-]{36}$").expect("static regex");
    if !uuid.is_match(native) || reference["source"] != format!("herdr:{harness}") {
        return Err(other("ValueError"));
    }
    let info = rpc_pane("pane.process_info", req(pane, "pane_id")?, "process_info")?;
    let foreground = req(&info, "foreground_processes")?.as_array().ok_or_else(|| other("TypeError"))?;
    let mut processes = Vec::new();
    for process in foreground {
        let name = match process.get("name") {
            None => "",
            Some(name) => name.as_str().ok_or_else(|| other("TypeError"))?,
        };
        if Path::new(name).file_name().and_then(|value| value.to_str()) == Some(harness) {
            processes.push(process);
        }
    }
    if processes.len() != 1 {
        return Err(other("ValueError"));
    }
    let pid = req(processes[0], "pid")?.clone();
    let stamp = ps(&["-p", &number_text(&pid), "-o", "lstart=", "-o", "comm="])?;
    if stamp.is_empty() {
        return Err(other("ValueError"));
    }
    let mut cursor = pid.as_i64().ok_or_else(|| other("TypeError"))?;
    let mut reached = false;
    for _ in 0..32 {
        if req(&info, "shell_pid")?.as_i64() == Some(cursor) {
            reached = true;
            break;
        }
        let parent = ps(&["-p", &cursor.to_string(), "-o", "ppid="])?;
        cursor = parent.parse::<i64>().map_err(|_| other("ValueError"))?;
        if cursor <= 1 {
            return Err(other("ValueError"));
        }
    }
    if !reached {
        return Err(other("ValueError"));
    }
    Ok((harness.to_owned(), native.to_owned(), pid, stamp))
}

/// `bound_parent`: verify the official parent and this exact TUI before reading.
fn bound_parent(scope: &Value, phase: &mut Value) -> QResult<Bound> {
    *phase = json!("herdr_scope");
    let socket = socket_path()?;
    let generation = inode(&socket)?;
    let view = rpc_pane("pane.get", req(scope, "view_pane")?, "pane")?;
    let parent = rpc_pane("pane.get", req(scope, "parent_pane")?, "pane")?;
    if req(scope, "view_pid")?.as_u64() != Some(current_pid()) {
        return Err(QErr::Scope("not this TUI process".into()));
    }
    let view_info = rpc_pane("pane.process_info", &scope["view_pane"], "process_info")?;
    let processes = req(&view_info, "foreground_processes")?.as_array().ok_or_else(|| other("TypeError"))?;
    if !processes.iter().any(|process| process["pid"] == scope["view_pid"]) {
        return Err(QErr::Scope("TUI process outside bound pane".into()));
    }
    if req(scope, "socket_generation")?.as_u64() != Some(generation)
        || req(&view, "terminal_id")? != req(scope, "view_terminal")?
        || req(&parent, "terminal_id")? != req(scope, "parent_terminal")?
        || req(&parent, "tab_id")? != req(&view, "tab_id")?
        || req(&parent, "workspace_id")? != req(&view, "workspace_id")? {
        return Err(QErr::Scope("TUI scope changed".into()));
    }
    if !truthy(&parent["agent_session"]) {
        return Ok(Bound::Unbound);
    }
    if parent["agent_session"] != *req(scope, "parent_session")? {
        return Err(QErr::Scope("parent conversation changed".into()));
    }
    *phase = json!("parent_identity");
    let (harness, native, pid, stamp) = identity(&parent).map_err(|error| match error {
        QErr::Other(kind) if !matches!(kind.as_str(), "KeyError" | "TypeError" | "AttributeError") =>
            QErr::Scope("official parent identity unavailable".into()),
        error => error,
    })?;
    let pids = req(scope, "parent_cli_pids")?.as_array().ok_or_else(|| other("TypeError"))?;
    if harness != "codex" || !pids.contains(&pid) || *req(scope, "parent_stamp")? != json!(stamp) {
        return Err(QErr::Scope("parent Codex process changed".into()));
    }
    let binding = json!([native, pid, stamp]);
    if !scope["binding"].is_null() && scope["binding"] != binding {
        return Err(QErr::Scope("parent process recycled".into()));
    }
    Ok(Bound::Bound(Box::new(Context { socket, generation, view, parent, harness, native, pid, stamp })))
}

/// `recheck_parent`: the same occupant must remain after the read.
fn recheck_parent(scope: &Value, context: &Context, phase: &mut Value) -> QResult<()> {
    *phase = json!("herdr_recheck");
    let current = rpc_pane("pane.get", req(scope, "parent_pane")?, "pane")?;
    let current_view = rpc_pane("pane.get", req(scope, "view_pane")?, "pane")?;
    if inode(&context.socket)? != context.generation
        || current["agent_session"] != context.parent["agent_session"]
        || current["cwd"] != context.parent["cwd"]
        || req(&current, "terminal_id")? != req(&context.parent, "terminal_id")?
        || req(&current, "tab_id")? != req(&context.view, "tab_id")?
        || req(&current, "workspace_id")? != req(&context.view, "workspace_id")?
        || req(&current_view, "terminal_id")? != req(&context.view, "terminal_id")?
        || req(&current_view, "tab_id")? != req(&context.view, "tab_id")?
        || identity(&current)? != (context.harness.clone(), context.native.clone(), context.pid.clone(), context.stamp.clone()) {
        return Err(QErr::Scope("TUI occupant changed during read".into()));
    }
    Ok(())
}

// ---------------------------------------------------------------- queue read

fn queue_cli() -> Option<PathBuf> {
    let executable = |path: &Path| fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    let paths = env::var_os("PATH");
    ["vibe-agent-workspace", "vibe-request-queue"].into_iter().find_map(|name| {
        paths.iter().flat_map(|paths| env::split_paths(paths))
            .chain(std::iter::once(super::home().join(".local/bin")))
            .map(|dir| dir.join(name))
            .find(|path| executable(path))
    })
}

fn queue_timeout(scope: &Value) -> QResult<f64> {
    let Some(value) = scope.get("queue_timeout_seconds") else { return Ok(4.0) };
    let seconds = match value {
        Value::Number(number) => number.as_f64().ok_or_else(|| other("ValueError"))?,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::String(text) => text.trim().parse::<f64>().map_err(|_| other("ValueError"))?,
        _ => return Err(other("TypeError")),
    };
    if !(seconds > 0.0 && seconds <= 10.0) {
        return Err(other("ValueError"));
    }
    Ok(seconds)
}

fn locked(stderr: &[u8]) -> bool {
    Regex::new(r"(?i)\bdatabase (?:table )?is (?:locked|busy)\b").expect("static regex")
        .is_match(&String::from_utf8_lossy(stderr))
}

/// One public CLI read: deadline, 1 MiB bound and JSON decode. `Ok(Err(kind))` is a
/// transient read failure (deadline, timeout, JSON or locked/busy database).
fn read_queue(cli: &Path, args: &[String], cwd: &Path, deadline: Instant) -> QResult<std::result::Result<Value, String>> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(Err("TimeoutError".into()));
    }
    let output = match exec(cli, args, Some(cwd), remaining) {
        Ok(output) => output,
        Err(QErr::Other(kind)) if kind == "TimeoutExpired" => return Ok(Err(kind)),
        Err(error) => return Err(error),
    };
    if !output.success {
        // hud.py intends this transient path but its bytes/str regex raises TypeError (see report).
        return if locked(&output.stderr) { Ok(Err("CalledProcessError".into())) } else { Err(other("CalledProcessError")) };
    }
    if output.stdout_len > RESPONSE_LIMIT {
        return Err(other("ValueError"));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| other("UnicodeDecodeError"))?;
    Ok(serde_json::from_str(text).map_err(|_| "JSONDecodeError".to_owned()))
}

fn current_task(scope: &Value, phase: &mut Value) -> QResult<Value> {
    let context = match bound_parent(scope, phase)? {
        Bound::Unbound => None,
        Bound::Bound(context) => Some(context),
    };
    let cwd = match &context {
        None => env::current_dir().map_err(|error| other(io_name(&error)))?,
        Some(context) => {
            let info = rpc_pane("pane.process_info", req(scope, "parent_pane")?, "process_info")?;
            let processes = req(&info, "foreground_processes")?.as_array().ok_or_else(|| other("TypeError"))?
                .iter().filter(|process| process["pid"] == context.pid).collect::<Vec<_>>();
            let cwd = &context.parent["cwd"];
            let path = cwd.as_str().map(PathBuf::from);
            if processes.len() != 1 || processes[0]["cwd"] != *cwd
                || !path.as_ref().is_some_and(|path| path.is_absolute() && path.is_dir()) {
                return Err(QErr::Scope("parent pane and Codex cwd do not match".into()));
            }
            path.unwrap_or_default()
        }
    };
    let cli = queue_cli().ok_or_else(|| other("ValueError"))?;
    let deadline = Instant::now() + Duration::from_secs_f64(queue_timeout(scope)?);
    let mut args = vec!["queue-list".to_owned(), "--all".to_owned()];
    if let Some(context) = &context {
        args.extend(["--tool".to_owned(), "codex".to_owned(), "--conversation-id".to_owned(), context.native.clone()]);
    }
    args.push("--json".to_owned());
    *phase = json!("queue_list");
    let listed = match read_queue(&cli, &args, &cwd, deadline)? {
        Ok(listed) => listed,
        Err(error_type) => {
            if let Some(context) = &context { recheck_parent(scope, context, phase)?; }
            *phase = json!("queue_list");
            return Ok(json!({"state":"transient_failure","view":"unified","read_only":true,"binding":null,
                "error_type":error_type}));
        }
    };
    if !listed.is_object() {
        return Err(other("ValueError"));
    }
    match &context {
        None => if !matches!(bound_parent(scope, phase)?, Bound::Unbound) {
            return Err(QErr::Scope("TUI parent changed during public queue read".into()));
        },
        Some(context) => {
            recheck_parent(scope, context, phase)?;
            // Display cache for the parent's sidebar task name; never changes the result.
            let items = if has(&listed, "api_version") { &listed["items"] } else { &listed["result"]["items"] };
            if let Some(items) = items.as_array() {
                let _ = publish_sidebar_queue(&context.socket, context.generation, &context.parent,
                    &context.harness, &context.native, items);
            }
        }
    }
    let envelope = if has(&listed, "api_version") { json!({"ok":true,"result":listed}) } else { listed };
    let mut result = project(&envelope, false)?;
    result["queue_api"]["source_cli"] = json!(cli.to_string_lossy());
    result["queue_api"]["operation"] = json!("queue-list");
    Ok(result)
}

/// Entry point equal to `python3 -B hud.py --current-task <scope>` including `__main__`
/// post-processing and the scoped observation receipt.
pub(crate) fn observe(scope: &Value) -> Value {
    let mut phase = Value::Null;
    let outcome = if scope.is_object() { current_task(scope, &mut phase) } else { Err(other("TypeError")) };
    let (mut result, error_type) = match outcome {
        Ok(result) => (result, Value::Null),
        Err(QErr::Scope(reason)) => (json!({"state":"unconnected","reason":reason}), json!("ScopeError")),
        Err(QErr::Other(kind)) => (json!({"state":"failed"}), json!(kind)),
    };
    if !has(&result, "view") { result["view"] = json!("unified"); }
    if !has(&result, "read_only") { result["read_only"] = json!(true); }
    result["phase"] = phase.clone();
    if !error_type.is_null() || !has(&result, "error_type") {
        result["error_type"] = error_type;
    }
    if let Ok(socket) = socket_path() {
        let _ = observation_receipt(&socket, scope, &result, &phase);
    }
    result
}

// ---------------------------------------------------------------- projection

fn legacy_order(definition: &str, version: i64) -> Option<Vec<&'static str>> {
    let deploy = || LEGACY_STAGE_PREFIX.iter().chain(LEGACY_DEPLOY_TAIL.iter()).copied().collect::<Vec<_>>();
    match (definition, version) {
        ("common-workflow", 1) => Some(LEGACY_STAGE_PREFIX.iter().copied().chain(["verify", "report"]).collect()),
        ("common-workflow", 2 | 3) | ("deployment-workflow", 1..=3) => Some(deploy()),
        ("deployment-workflow", 4) => Some(LEGACY_STAGE_PREFIX.iter().copied()
            .chain(["local_verify", "report", "deploy", "requester_confirm"]).collect()),
        _ => None,
    }
}

fn legacy_alias(key: &str) -> &str {
    match key {
        "requirements" => "plan",
        "verify" => "local_verify",
        "deploy_prepare" => "deploy",
        "request_review" => "requester_confirm",
        other => other,
    }
}

/// `queue_stage_display`: known legacy definitions in the common order.
fn stage_display(workflow: &Value, current: &Value, completed: &HashSet<String>) -> QResult<(Value, Value)> {
    let (spec_len, mut stages): (usize, Vec<(String, String)>) = match workflow.as_object().map(|map| map.get("stages")) {
        None | Some(None) => (0, Vec::new()),
        Some(Some(Value::Array(specs))) => (specs.len(), specs.iter().filter_map(|stage| {
            Some((stage["id"].as_str()?.to_owned(), stage["label"].as_str()?.to_owned()))
        }).collect()),
        Some(Some(Value::String(text))) => (text.chars().count(), Vec::new()),
        Some(Some(Value::Object(map))) => (map.len(), Vec::new()),
        Some(Some(_)) => return Err(other("TypeError")),
    };
    let mut current = current.clone();
    let mut current_id = if current.is_object() { current["id"].clone() } else { Value::Null };
    let mut completed = completed.clone();
    let schema = &workflow["schema_version"];
    let expected = (workflow.is_object() && workflow["execution_binding"] == json!(false)
        && (schema.is_null() || schema.as_f64() == Some(2.0))
        && workflow["definition_id"].is_string() && is_int(&workflow["version"]))
        .then(|| workflow["version"].as_i64().and_then(|version| legacy_order(workflow["definition_id"].as_str()?, version)))
        .flatten();
    if let Some(expected) = expected.filter(|expected| stages.len() == spec_len
        && stages.iter().map(|(key, _)| key.as_str()).eq(expected.iter().copied())) {
        completed = COMMON_STAGE_LABELS.iter().filter(|(key, _)| {
            let members = expected.iter().filter(|member| legacy_alias(member) == *key).collect::<Vec<_>>();
            !members.is_empty() && members.iter().all(|member| completed.contains(**member))
        }).map(|(key, _)| (*key).to_owned()).collect();
        if let Some(id) = current_id.as_str().filter(|id| expected.contains(id)) {
            let alias = legacy_alias(id).to_owned();
            let position = COMMON_STAGE_LABELS.iter().position(|(key, _)| *key == alias).unwrap_or(0);
            current["id"] = json!(alias);
            current["label"] = json!(COMMON_STAGE_LABELS[position].1);
            current["current_position"] = json!(position + 1);
            current["total_stages"] = json!(COMMON_STAGE_LABELS.len());
            current_id = json!(alias);
        }
        stages = COMMON_STAGE_LABELS.iter().map(|(key, label)| ((*key).to_owned(), (*label).to_owned())).collect();
    }
    let flow = stages.into_iter().map(|(key, label)| {
        let state = if current_id == json!(key) { "current" } else if completed.contains(&key) { "completed" } else { "neutral" };
        json!({"id":key,"label":label,"state":state})
    }).collect::<Vec<_>>();
    Ok((Value::Array(flow), current))
}

fn status_label(status: &str) -> Option<&'static str> {
    Some(match status {
        "queued" => "대기",
        "in_progress" => "진행 중",
        "confirmation_wait" => "확인 대기",
        "condition_wait" => "조건 대기",
        "on_hold" => "보류",
        "done" => "완료",
        "cancelled" => "취소",
        _ => return None,
    })
}

/// D9 child progress contract (hud.py 631-642). `None` progress is valid unless company mode.
pub(crate) fn progress_valid(progress: &Value, company: bool) -> bool {
    if progress.is_null() && !company {
        return true;
    }
    if !progress.is_object()
        || ["numerator", "denominator"].iter().any(|key| !is_int(&progress[*key]) || progress[*key].as_i64().is_some_and(|n| n < 0))
        || !progress["complete"].is_boolean() {
        return false;
    }
    let denominator = progress["denominator"].as_f64().unwrap_or(0.0);
    let percent = &progress["percent"];
    !((denominator == 0.0 && !percent.is_null())
        || (!percent.is_null() && !percent.as_f64().is_some_and(|p| (0.0..=100.0).contains(&p)))
        || (denominator > 0.0 && progress["complete"] == json!(true) && percent.is_null()))
}

fn user_report(input: &Value) -> Value {
    let reported = match input.as_object() {
        Some(map) => match map.get("text") {
            None => Value::Null,
            Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
            Some(_) => Value::Null,
        },
        None => Value::Null,
    };
    let mut report = Map::new();
    if let Some(reported) = reported.as_object() {
        for key in ["current_description", "next_action", "user_reported_current_progress"] {
            if let Some(text) = reported.get(key).filter(|value| value.is_string()) {
                report.insert(key.to_owned(), text.clone());
            }
        }
        if let Some(text) = reported.get("user_reported_current_progress").and_then(|progress| progress["text"].as_str()) {
            report.insert("user_reported_current_progress".to_owned(), json!(text));
        }
    }
    Value::Object(report)
}

/// `queue_projection`: one server-ordered queue without inferring business metadata.
pub(crate) fn project(envelope: &Value, company: bool) -> QResult<Value> {
    let invalid = || other("ValueError");
    let api_version = if company { COMPANY_QUEUE_API_VERSION } else { QUEUE_API_VERSION };
    let snapshot = &envelope["result"];
    let contract_ready = if has(snapshot, "contract_ready") { snapshot["contract_ready"].clone() } else { json!(!company) };
    if envelope["ok"] != json!(true) || !snapshot.is_object() || snapshot["api_version"] != api_version
        || contract_ready != json!(true) || !snapshot["api_ready"].is_boolean()
        || snapshot["scope"] != (if company { "company" } else { "queue" }) || !has(snapshot, "ordering")
        || !snapshot["items"].is_array() {
        return Err(invalid());
    }
    let mut records = Vec::new();
    let mut seen = HashSet::new();
    for item in snapshot["items"].as_array().into_iter().flatten() {
        if !item.is_object() || !is_int(&item["id"]) || (company && item["scope"] != "company")
            || !seen.insert(item["id"].to_string()) {
            return Err(invalid());
        }
        if (!company && !has(item, "classification"))
            || !matches!(&item["classification"], Value::Null) && item["classification"] != "work" && item["classification"] != "personal" {
            return Err(invalid());
        }
        let status = &item["business_status"];
        let label = match status {
            Value::Null => {
                if company || !item["business_status_label"].is_null() { return Err(invalid()); }
                None
            }
            Value::Array(_) | Value::Object(_) => return Err(other("TypeError")),
            _ => {
                let label = status.as_str().and_then(status_label).ok_or_else(invalid)?;
                let sent = if has(item, "business_status_label") { item["business_status_label"].clone() } else { json!(label) };
                if sent != json!(label) { return Err(invalid()); }
                Some(label)
            }
        };
        let present = &item["metadata_present"];
        if !present.is_null() && !present.is_boolean() {
            return Err(invalid());
        }
        if *present == json!(false) && ["business_status", "business_workflow", "business_current_stage"].iter().any(|key| !item[*key].is_null()) {
            return Err(invalid());
        }
        let title = &item["title"];
        if (!title.is_null() && !title.is_string())
            || ((company || !item["received_at"].is_null()) && !item["received_at"].is_string())
            || ["urgent", "important"].iter().any(|key| !item[*key].is_null() && !item[*key].is_boolean()) {
            return Err(invalid());
        }
        let parent = &item["parent_queue_id"];
        if !parent.is_null() && (!is_int(parent) || !item["parent_title"].is_string()) {
            return Err(invalid());
        }
        if !progress_valid(&item["progress"], company) {
            return Err(invalid());
        }
        if company && matches!(status.as_str(), Some("done" | "cancelled")) {
            continue;
        }
        let mut record = item.as_object().cloned().unwrap_or_default();
        record.entry("business_workflow").or_insert(Value::Null);
        record.entry("business_current_stage").or_insert(Value::Null);
        let title_missing = title.as_str().is_none_or(|text| text.chars().all(py_space));
        record.insert("business_status_label".into(), json!(label));
        record.insert("text".into(), if title_missing { json!("제목 없음") } else { title.clone() });
        record.insert("title_missing".into(), json!(title_missing));
        record.insert("state".into(), json!(label));
        record.insert("queue_status".into(), item["execution_status"].clone());
        record.insert("stage".into(), item["phase"].clone());
        record.insert("needs_review".into(), json!(*status == "confirmation_wait"));
        let empty = Vec::new();
        let statuses = match item.get("business_stage_statuses") {
            None => &empty,
            Some(statuses) => statuses.as_array().ok_or_else(invalid)?,
        };
        let completed = statuses.iter().filter(|entry| entry["status"] == "completed")
            .filter_map(|entry| entry["id"].as_str().map(str::to_owned)).collect::<HashSet<_>>();
        let (flow, current) = stage_display(&item["business_workflow"], &record["business_current_stage"], &completed)?;
        record.insert("workflow_flow".into(), flow);
        if !company {
            record.insert("stage".into(), if current.is_object() { current["id"].clone() } else { Value::Null });
        }
        record.insert("business_current_stage".into(), current);
        record.insert("importance_label".into(), json!(match item["important"] {
            Value::Bool(true) => "중요", Value::Bool(false) => "비중요", _ => "",
        }));
        record.insert("user_report".into(), user_report(&item["latest_user_input"]));
        records.push(Value::Object(record));
    }
    let queued = records.iter().filter(|row| row["business_status"] == "queued").count();
    let review = records.iter().filter(|row| row["needs_review"] == json!(true)).count();
    let api = json!({"api_version":api_version,"contract_ready":snapshot["contract_ready"],
        "api_ready":snapshot["api_ready"],"synthetic":snapshot["synthetic"] == json!(true)});
    let mut result = json!({"state":"observed","view":if company { "company" } else { "unified" },"read_only":true,
        "binding":null,"reason":"단일 큐 조회 전용 · 상태 변경·실행·완료 확인 없음",
        "ordering":snapshot["ordering"],"total":records.len(),"records":records,
        "queued_count":queued,"review_count":review,"observed_at":observed_at(),"limited":false});
    result[if company { "company_api" } else { "queue_api" }] = api;
    Ok(result)
}

// ---------------------------------------------------------------- local files

fn local_offset_seconds() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        let text = run("date", &["+%z"], Duration::from_millis(500)).unwrap_or_default();
        let digits = text.get(1..5).and_then(|value| value.parse::<i64>().ok()).unwrap_or(0);
        let seconds = digits / 100 * 3600 + digits % 100 * 60;
        if text.starts_with('-') { -seconds } else { seconds }
    })
}

/// `datetime.now().astimezone().isoformat()` (offset read once per process).
fn observed_at() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let offset = local_offset_seconds();
    let local = now.as_secs() as i64 + offset;
    let (days, seconds) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let micros = now.subsec_micros();
    let fraction = if micros == 0 { String::new() } else { format!(".{micros:06}") };
    let sign = if offset < 0 { '-' } else { '+' };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{fraction}{sign}{:02}:{:02}",
        seconds / 3600, seconds % 3600 / 60, seconds % 60, offset.abs() / 3600, offset.abs() % 3600 / 60)
}

fn safe_pane(pane: &str) -> bool {
    !pane.is_empty() && pane.chars().all(|c| c.is_ascii_alphanumeric() || ":_-".contains(c))
}

#[cfg(target_os = "macos")]
const O_NOFOLLOW: i32 = 0x0100;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const O_NOFOLLOW: i32 = 0o100000;
#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const O_NOFOLLOW: i32 = 0;

/// `observation_receipt`: stage/type metadata only for this exact TUI (0600, no symlink).
fn observation_receipt(socket: &Path, scope: &Value, result: &Value, phase: &Value) -> io::Result<()> {
    let pane = scope["view_pane"].as_str().unwrap_or_default();
    if scope["view_pid"].as_u64() != Some(current_pid()) || !safe_pane(pane) || scope["socket_generation"].is_null() {
        return Ok(());
    }
    let path = socket.with_extension(format!("vibe-subagents-{}-{pane}.observation.json", number_text(&scope["socket_generation"])));
    if O_NOFOLLOW == 0 && fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Ok(());
    }
    let mut file = OpenOptions::new().write(true).create(true).truncate(true)
        .custom_flags(O_NOFOLLOW).mode(0o600).open(path)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    file.write_all(json!({"state":result["state"],"phase":phase,"error_type":result["error_type"],
        "error_module":null,"python_executable":null,"python_version":null,"engine":"rust",
        "observed_at":now}).to_string().as_bytes())
}

/// `short_title`: control/format/private-use characters become spaces, whitespace collapses.
fn short_title(text: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}'
        | '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{10ffff}');
    let cleaned = text.chars().map(|c| if hidden(c) { ' ' } else { c }).collect::<String>();
    cleaned.split(py_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ").chars().take(100).collect()
}

fn sidebar_queue_path(socket: &Path, generation: u64, pane: &str) -> QResult<PathBuf> {
    if !safe_pane(pane) {
        return Err(other("ValueError"));
    }
    Ok(socket.with_extension(format!("vibe-sidebar-{generation}-{pane}.json")))
}

/// `publish_sidebar_queue`: atomic tmp→rename cache of the parent's one running item.
fn publish_sidebar_queue(socket: &Path, generation: u64, parent: &Value, harness: &str, native: &str, items: &[Value]) -> QResult<()> {
    let path = sidebar_queue_path(socket, generation, req(parent, "pane_id")?.as_str().ok_or_else(|| other("TypeError"))?)?;
    let owned = items.iter().filter(|item| item["owner_tool"] == harness
        && item["owner_conversation_id"] == native && item["status"] == "running").collect::<Vec<_>>();
    let mut task = String::new();
    if let [item] = owned.as_slice() {
        let metadata = if item["request_data"].is_object() { &item["request_data"] } else { &Value::Null };
        let control = &metadata["control"];
        let wait = if truthy(&control["wait"]) { &control["wait"] } else { &Value::Null };
        let state = match wait["kind"].as_str() {
            Some("external") => "외부 대기",
            Some("user") => "답변 대기",
            _ if truthy(wait) => "의존 대기",
            _ => "",
        };
        let source = [&metadata["goal"], &item["text"]].into_iter().find(|value| truthy(value))
            .map(|value| value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()))
            .unwrap_or_else(|| "작업명 미확인".into());
        let title = short_title(&source);
        task = [format!("#{}", number_text(req(item, "id")?)), title, state.to_owned()]
            .into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
    }
    let body = json!({"terminal_id":req(parent, "terminal_id")?,"cwd":req(parent, "cwd")?,
        "agent_session":req(parent, "agent_session")?,
        "at":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64(),
        "task":task,"ambiguous":owned.len() > 1});
    let name = path.file_name().and_then(|name| name.to_str()).ok_or_else(|| other("ValueError"))?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_nanos();
    let temporary = path.with_file_name(format!("{name}.{}{nonce:x}", std::process::id()));
    let written = (|| -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
        file.write_all(body.to_string().as_bytes())?;
        fs::rename(&temporary, &path)
    })();
    let _ = fs::remove_file(&temporary);
    written.map_err(|error| other(io_name(&error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(value: Value) -> bool {
        progress_valid(&value, false)
    }

    #[test]
    fn progress_rule_1_requires_object() {
        assert!(progress(json!(null)));
        assert!(progress(json!({"numerator":0,"denominator":0,"complete":false,"percent":null})));
        assert!(!progress(json!([0, 0])));
        assert!(!progress(json!("1/3")));
        assert!(!progress_valid(&json!(null), true), "company mode requires progress");
    }

    #[test]
    fn progress_rule_2_counts_are_non_negative_integers_not_bool() {
        assert!(progress(json!({"numerator":1,"denominator":3,"complete":false,"percent":33.3})));
        assert!(!progress(json!({"numerator":-1,"denominator":3,"complete":false})));
        assert!(!progress(json!({"numerator":1.0,"denominator":3,"complete":false})));
        assert!(!progress(json!({"numerator":true,"denominator":3,"complete":false})));
        assert!(!progress(json!({"numerator":1,"complete":false})));
    }

    #[test]
    fn progress_rule_3_complete_is_bool() {
        assert!(progress(json!({"numerator":0,"denominator":0,"complete":true})));
        assert!(!progress(json!({"numerator":0,"denominator":0,"complete":0})));
        assert!(!progress(json!({"numerator":0,"denominator":0})));
    }

    #[test]
    fn progress_rule_4_zero_denominator_has_no_percent() {
        assert!(progress(json!({"numerator":0,"denominator":0,"complete":false,"percent":null})));
        assert!(!progress(json!({"numerator":0,"denominator":0,"complete":false,"percent":0})));
    }

    #[test]
    fn progress_rule_5_percent_is_number_in_range() {
        assert!(progress(json!({"numerator":3,"denominator":3,"complete":true,"percent":100})));
        assert!(progress(json!({"numerator":0,"denominator":3,"complete":true,"percent":0.0})));
        assert!(!progress(json!({"numerator":1,"denominator":3,"complete":true,"percent":100.5})));
        assert!(!progress(json!({"numerator":1,"denominator":3,"complete":true,"percent":-1})));
        assert!(!progress(json!({"numerator":1,"denominator":3,"complete":true,"percent":"33"})));
        assert!(!progress(json!({"numerator":1,"denominator":3,"complete":true,"percent":true})));
    }

    #[test]
    fn progress_rule_6_complete_positive_denominator_requires_percent() {
        assert!(progress(json!({"numerator":1,"denominator":3,"complete":true,"percent":33.3})));
        assert!(!progress(json!({"numerator":1,"denominator":3,"complete":true,"percent":null})));
        assert!(!progress(json!({"numerator":1,"denominator":3,"complete":true})));
        // complete=false allows both the Q2 server percent (#15) and the older null percent.
        assert!(progress(json!({"numerator":1,"denominator":3,"complete":false,"percent":33.333333333333336})));
        assert!(progress(json!({"numerator":1,"denominator":3,"complete":false,"percent":null})));
    }

    fn envelope(items: Value) -> Value {
        json!({"ok":true,"result":{"api_version":"queue/v1","contract_ready":true,"api_ready":true,
            "scope":"queue","ordering":{"mode":"flat"},"items":items}})
    }

    fn item(id: i64) -> Value {
        json!({"id":id,"classification":"work","title":"작업","business_status":"queued",
            "business_status_label":"대기","received_at":"2026-12-01 00:00:00"})
    }

    #[test]
    fn contract_violation_fails_whole_response() {
        let mut bad = item(1);
        bad["progress"] = json!({"numerator":1,"denominator":3,"complete":true,"percent":null});
        assert_eq!(project(&envelope(json!([item(2), bad])), false).unwrap_err(), other("ValueError"));
        let mut label = item(3);
        label["business_status_label"] = json!("진행 중");
        assert!(project(&envelope(json!([label])), false).is_err());
        assert!(project(&envelope(json!([item(4), item(4)])), false).is_err());
        let mut version = envelope(json!([]));
        version["result"]["api_version"] = json!("queue/v2");
        assert!(project(&version, false).is_err());
        let observed = project(&envelope(json!([item(5)])), false).unwrap();
        assert_eq!((observed["state"].as_str(), observed["total"].as_u64()), (Some("observed"), Some(1)));
    }

    #[test]
    fn observe_maps_errors_to_python_main_shape() {
        let result = observe(&json!("not a scope"));
        assert_eq!(result["state"], "failed");
        assert_eq!(result["view"], "unified");
        assert_eq!(result["read_only"], true);
        assert_eq!(result["error_type"], "TypeError");
        assert!(result["phase"].is_null());
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("vibe-queue-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("fake-queue");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn cli_read_classifies_locked_timeout_size_and_json() {
        let dir = temp_dir("cli");
        let deadline = || Instant::now() + Duration::from_secs(3);
        let read = |body: &str, deadline: Instant| read_queue(&script(&dir, body), &[], &dir, deadline);
        assert_eq!(read("echo 'Error: database is locked' >&2; exit 1", deadline()), Ok(Err("CalledProcessError".into())));
        assert_eq!(read("echo 'database table is BUSY' >&2; exit 1", deadline()), Ok(Err("CalledProcessError".into())));
        assert_eq!(read("echo 'other failure' >&2; exit 1", deadline()), Err(other("CalledProcessError")));
        assert_eq!(read("echo not-json", deadline()), Ok(Err("JSONDecodeError".into())));
        assert_eq!(read("sleep 2", Instant::now() + Duration::from_millis(200)), Ok(Err("TimeoutExpired".into())));
        assert_eq!(read("head -c 1048577 /dev/zero", deadline()), Err(other("ValueError")));
        assert_eq!(read("echo '{\"a\":1}'", deadline()), Ok(Ok(json!({"a":1}))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidebar_cache_and_receipt_keep_python_paths_and_fields() {
        let dir = temp_dir("cache");
        let socket = dir.join("herdr.sock");
        let parent = json!({"pane_id":"w1:p2","terminal_id":"t1","cwd":"/tmp","agent_session":{"value":"x"}});
        let running = json!({"id":7,"owner_tool":"codex","owner_conversation_id":"n","status":"running",
            "request_data":{"goal":"목표\n  이름","control":{"wait":{"kind":"user"}}}});
        publish_sidebar_queue(&socket, 9, &parent, "codex", "n", &[running.clone()]).unwrap();
        let path = dir.join("herdr.vibe-sidebar-9-w1:p2.json");
        let cached: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cached["task"], "#7 · 목표 이름 · 답변 대기");
        assert_eq!((cached["terminal_id"].as_str(), cached["ambiguous"].as_bool()), (Some("t1"), Some(false)));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        publish_sidebar_queue(&socket, 9, &parent, "codex", "n", &[running.clone(), running]).unwrap();
        let cached: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((cached["task"].as_str(), cached["ambiguous"].as_bool()), (Some(""), Some(true)));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file remains");
        assert!(sidebar_queue_path(&socket, 9, "../x").is_err());

        let scope = json!({"view_pid":current_pid(),"view_pane":"w1:p3","socket_generation":9});
        let result = json!({"state":"observed","error_type":null});
        observation_receipt(&socket, &scope, &result, &json!("herdr_recheck")).unwrap();
        let receipt: Value = serde_json::from_str(&fs::read_to_string(
            dir.join("herdr.vibe-subagents-9-w1:p3.observation.json")).unwrap()).unwrap();
        assert_eq!((receipt["state"].as_str(), receipt["phase"].as_str()), (Some("observed"), Some("herdr_recheck")));
        assert!(receipt["observed_at"].is_f64());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn observed_at_matches_python_isoformat_shape() {
        let at = observed_at();
        let pattern = Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{6})?[+-]\d{2}:\d{2}$").unwrap();
        assert!(pattern.is_match(&at), "{at}");
    }

    // ---- Python `queue_projection` equivalence (observed_at excluded) ----

    fn fixtures() -> Vec<(String, Value)> {
        let workflow = |definition: &str, version: i64, ids: &[&str]| json!({"definition_id":definition,"version":version,
            "execution_binding":false,"schema_version":2,
            "stages":ids.iter().map(|id| json!({"id":id,"label":format!("L-{id}")})).collect::<Vec<_>>()});
        let deploy = ["intake","requirements","plan","test_design","implement","local_verify","deploy_prepare","deploy","request_review","requester_confirm"];
        let common1 = ["intake","requirements","plan","test_design","implement","verify","report"];
        let mut items = Vec::new();
        let mut base = |id: i64, extra: Value| {
            let mut value = item(id);
            for (key, field) in extra.as_object().unwrap() { value[key] = field.clone(); }
            items.push(value);
        };
        base(15, json!({"business_status":"in_progress","business_status_label":"진행 중","important":true,
            "progress":{"numerator":1,"denominator":3,"percent":33.333333333333336,"complete":false},
            "business_workflow":workflow("deployment-workflow", 2, &deploy),
            "business_current_stage":{"id":"request_review","label":"검토"},
            "business_stage_statuses":[{"id":"intake","status":"completed"},{"id":"requirements","status":"completed"},
                {"id":"plan","status":"completed"},{"id":"deploy_prepare","status":"completed"}]}));
        base(16, json!({"progress":{"numerator":0,"denominator":0,"percent":null,"complete":false},
            "parent_queue_id":15,"parent_title":"상위","important":false,
            "business_workflow":workflow("common-workflow", 1, &common1),
            "business_current_stage":{"id":"verify"},
            "business_stage_statuses":[{"id":"verify","status":"completed"},{"id":"plan","status":"completed"}]}));
        base(17, json!({"progress":{"numerator":2,"denominator":4,"percent":null,"complete":false},
            "business_status":"done","business_status_label":"완료","phase":"report","execution_status":"done"}));
        base(18, json!({"business_status":"cancelled","business_status_label":"취소"}));
        base(19, json!({"title":null,"classification":null,"business_status":"confirmation_wait","business_status_label":"확인 대기",
            "latest_user_input":{"text":"{\"current_description\":\"설명\",\"next_action\":\"다음\",\"user_reported_current_progress\":{\"text\":\"절반\"},\"x\":1}"}}));
        base(20, json!({"title":"  \u{3000}\u{1c}","classification":"personal","business_status":null,"business_status_label":null,
            "latest_user_input":{"text":"not json"},"metadata_present":false,"business_workflow":null}));
        base(21, json!({"latest_user_input":{"text":"[1,2]"},"business_workflow":workflow("deployment-workflow", 4,
            &["intake","requirements","plan","test_design","implement","local_verify","report","deploy","requester_confirm"]),
            "business_current_stage":"implement","metadata_present":true}));
        base(22, json!({"business_workflow":{"definition_id":"custom","version":1,"stages":[{"id":"a","label":"A"},{"id":"b"}]},
            "business_current_stage":{"id":"a"},"business_stage_statuses":[{"id":"b","status":"completed"}],
            "latest_user_input":{"text":"{\"user_reported_current_progress\":\"문자열 진행\"}"}}));
        base(23, json!({"business_workflow":{"definition_id":"deployment-workflow","version":2,"execution_binding":true,
            "stages":deploy.iter().map(|id| json!({"id":id,"label":id})).collect::<Vec<_>>()},
            "business_current_stage":{"id":"plan"},"latest_user_input":{"text":5}}));
        base(24, json!({"business_workflow":{"definition_id":"deployment-workflow","version":3,"execution_binding":false,
            "schema_version":2.0,"stages":deploy.iter().map(|id| json!({"id":id,"label":id})).collect::<Vec<_>>()},
            "business_current_stage":{"id":"unknown"},"business_stage_statuses":"bad"}));
        let mut cases = vec![("mixed".to_owned(), envelope(Value::Array(items.clone())))];
        let mut without_items = items.clone();
        without_items.truncate(9);
        cases.push(("mixed-without-bad-statuses".to_owned(), envelope(Value::Array(without_items.clone()))));
        let mut legacy_server = envelope(Value::Array(without_items));
        legacy_server["result"].as_object_mut().unwrap().remove("contract_ready");
        legacy_server["result"]["synthetic"] = json!(true);
        cases.push(("contract-ready-default-synthetic".to_owned(), legacy_server));
        let invalid = |name: &str, patch: Value| {
            let mut value = item(30);
            for (key, field) in patch.as_object().unwrap() { value[key] = field.clone(); }
            (name.to_owned(), envelope(json!([value])))
        };
        cases.push(invalid("bad-classification", json!({"classification":"home"})));
        let mut missing = item(31);
        missing.as_object_mut().unwrap().remove("classification");
        cases.push(("missing-classification".to_owned(), envelope(json!([missing]))));
        cases.push(invalid("bad-status-label", json!({"business_status_label":"진행 중"})));
        cases.push(invalid("null-status-with-label", json!({"business_status":null})));
        cases.push(invalid("metadata-conflict", json!({"metadata_present":false})));
        cases.push(invalid("bad-parent", json!({"parent_queue_id":3})));
        cases.push(invalid("bool-priority", json!({"urgent":"yes"})));
        cases.push(invalid("complete-without-percent", json!({"progress":{"numerator":1,"denominator":2,"complete":true}})));
        cases.push(invalid("explicit-null-label", json!({"business_status":"cancelled","business_status_label":null})));
        cases.push(invalid("null-stages", json!({"business_workflow":{"stages":null}})));
        cases.push(invalid("string-stages", json!({"business_workflow":{"stages":"ab"}})));
        cases.push(("not-ok".to_owned(), json!({"ok":false,"result":{}})));
        if let Some(path) = env::var_os("VIBE_QUEUE_LIVE_FIXTURE") {
            let live: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            let live = if has(&live, "api_version") { json!({"ok":true,"result":live}) } else { live };
            cases.push(("live".to_owned(), live));
        }
        cases
    }

    fn python_projection(envelope: &Value) -> Option<Value> {
        let hud = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hud.py");
        let program = "import importlib.util,json,sys\n\
            spec=importlib.util.spec_from_file_location('hud',sys.argv[1]);hud=importlib.util.module_from_spec(spec);spec.loader.exec_module(hud)\n\
            try:\n r=hud.queue_projection(json.load(sys.stdin)); r.pop('observed_at',None); print(json.dumps({'ok':r}))\n\
            except Exception as e:\n print(json.dumps({'error':type(e).__name__}))";
        let mut child = Command::new("python3").args(["-B", "-c", program]).arg(hud)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().ok()?;
        child.stdin.take()?.write_all(envelope.to_string().as_bytes()).ok()?;
        let output = child.wait_with_output().ok()?;
        serde_json::from_slice(&output.stdout).ok()
    }

    #[test]
    fn projection_matches_python_queue_projection() {
        let mut compared = 0;
        for (name, envelope) in fixtures() {
            let Some(python) = python_projection(&envelope) else { panic!("python3 hud.py unavailable for {name}") };
            let rust = match project(&envelope, false) {
                Ok(mut result) => { result.as_object_mut().unwrap().remove("observed_at"); json!({"ok":result}) }
                Err(QErr::Other(kind)) => json!({"error":kind}),
                Err(QErr::Scope(reason)) => json!({"error":reason}),
            };
            assert_eq!(rust, python, "fixture {name}");
            eprintln!("equivalence {name}: {}", if rust.get("ok").is_some() { "observed" } else { "rejected" });
            compared += 1;
        }
        assert!(compared >= 14);
    }
}
