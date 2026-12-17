use super::{plain, rpc, rpc_timeout, Result, ViewFrame};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use crossterm::{cursor, queue, terminal};
use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::UnicodeWidthStr;

mod notes;

pub const POPUP_SOCKET: &str = "VIBE_HERDR_WORK_LIST_SOCKET";
const SNAPSHOT_LIMIT: u64 = 1_048_576;
const BAR_TASK_ROWS: usize = 6;
const BAR_FIXED_ROWS: usize = 3; // Header, summary and shortcuts.
pub(super) const BAR_CONTENT_ROWS: usize = BAR_TASK_ROWS + BAR_FIXED_ROWS;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct List {
    selected: Option<i64>,
    top: usize,
    filter: usize,
    detail_top: usize,
}

const FILTERS: [(&str, Option<&str>); 3] =
    [("전체", None), ("업무", Some("work")), ("개인", Some("personal"))];

fn records(task: &Value) -> impl Iterator<Item = &Value> {
    task["records"].as_array().into_iter().flatten()
}

fn ready(task: &Value) -> bool {
    task["state"] == "observed" && task["queue_api"]["api_ready"] == true
        && task["queue_api"]["api_version"] == "queue/v1" && task["records"].is_array()
        && task["stale"] != true && task["queue_api"]["synthetic"] != true
}

fn is_root(record: &Value) -> bool {
    record["parent_queue_id"].is_null()
        && record["parent_link"]["parent_queue_id"].is_null()
        && record["source_parent_queue_id"].is_null()
        && record["source"]["kind"] != "subtask"
        && record["display_parent_hidden"] != true
        && record["display_parent_queue_id"].is_null()
        && !record["display_depth"].as_u64().is_some_and(|depth| depth > 0)
}

fn roots(task: &Value, filter: usize) -> Vec<&Value> {
    if !ready(task) { return Vec::new(); }
    records(task).filter(|record| is_root(record)
        && FILTERS[filter].1.is_none_or(|class| record["classification"] == class)).collect()
}

// A display ancestor can be hidden or promoted. Only actual edges identify children.
fn direct_parent(row: &Value) -> Option<i64> {
    let link = &row["parent_link"];
    if !link["child_queue_id"].is_null() && link["child_queue_id"] != row["id"] { return None; }
    let mut parent = None;
    for field in [&row["parent_queue_id"], &link["parent_queue_id"], &row["source_parent_queue_id"]] {
        if field.is_null() { continue; }
        let key = field.as_i64()?;
        if id(row) == Some(key) || parent.is_some_and(|old| old != key) { return None; }
        parent = Some(key);
    }
    parent
}

fn children_of<'a>(task: &'a Value, root: &Value) -> Vec<&'a Value> {
    let Some(key) = id(root) else { return Vec::new(); };
    records(task).filter(|row| direct_parent(row) == Some(key)
        && row["classification"] == root["classification"]).collect()
}

fn id(record: &Value) -> Option<i64> { record["id"].as_i64() }
fn caption(record: &Value) -> &str { record["text"].as_str().unwrap_or("제목 없음") }
fn status(record: &Value) -> &str { record["business_status_label"].as_str().unwrap_or("미확인") }

impl List {
    pub fn hint(&self) -> String {
        let filter = FILTERS[self.filter].0;
        if self.filter != 0 && self.selected.is_none() {
            format!("{filter} · f 전체 보기")
        } else {
            format!("{filter} · ↓ j/ㅓ · ↑ k/ㅏ · Enter 상세 · ▶ 선택 · Ctrl+r 설치판 갱신")
        }
    }

    pub fn reset_empty(&mut self, task: &Value) {
        if self.filter != 0 && roots(task, self.filter).is_empty() {
            *self = Self::default();
        }
    }

    fn next_filter(&mut self, task: &Value, body: usize) {
        self.filter = (self.filter + 1) % FILTERS.len();
        self.top = 0;
        let filtered = roots(task, self.filter);
        if self.position(&filtered).is_none() {
            self.selected = None;
            self.detail_top = 0;
            self.select(&filtered, 0, body);
        }
    }

    fn position(&self, rows: &[&Value]) -> Option<usize> {
        rows.iter().position(|row| id(row) == self.selected)
    }

    fn visible_top(&self, rows: &[&Value], height: usize) -> usize {
        let mut top = self.top.min(rows.len().saturating_sub(1));
        if let Some(pos) = self.position(rows) {
            top = top.min(pos).max(pos.saturating_sub(height.saturating_sub(1)));
        }
        top
    }

    fn select(&mut self, rows: &[&Value], index: usize, height: usize) {
        if let Some(record) = rows.get(index) {
            if self.selected != id(record) {
                self.detail_top = 0;
                self.selected = id(record);
            }
            self.top = self.visible_top(rows, height);
        }
    }

    fn move_selection(&mut self, rows: &[&Value], up: bool, height: usize) {
        let index = match self.position(rows) {
            Some(pos) if up => pos.saturating_sub(1),
            Some(pos) => (pos + 1).min(rows.len().saturating_sub(1)),
            None => 0,
        };
        self.select(rows, index, height);
    }

    fn packet(&self) -> Value {
        json!([self.selected, self.top, self.filter, self.detail_top])
    }

    fn decode(packet: &Value) -> Option<Self> {
        let fields = packet.as_array().filter(|fields| fields.len() == 4)?;
        Some(Self {
            selected: fields[0].as_i64(),
            top: fields[1].as_u64()?.try_into().ok()?,
            filter: usize::try_from(fields[2].as_u64()?).ok().filter(|i| *i < FILTERS.len())?,
            detail_top: fields[3].as_u64()?.try_into().ok()?,
        })
    }
}

fn cell(text: &str, width: usize) -> String {
    let text = plain(text, width);
    let padding = width.saturating_sub(text.width());
    format!("{text}{}", " ".repeat(padding))
}

// Match the terminal theme's dark background with a dedicated light header.
const HEADING: &str = "1;38;2;36;39;58;48;2;145;215;227";
const SELECTED: &str = "1;38;2;202;211;245;48;2;69;71;90";

fn styled(text: &str, color: &str, mono: &str) -> String {
    let code = if std::env::var_os("NO_COLOR").is_some() { mono } else { color };
    if code.is_empty() || text.is_empty() { return text.to_owned(); }
    format!("\x1b[{code}m{text}\x1b[0m")
}

fn state_color(record: &Value) -> &'static str {
    match record["business_status"].as_str() {
        Some("in_progress") => "1;36",
        Some("done") => "32",
        Some("queued" | "confirmation_wait" | "condition_wait" | "on_hold") => "33",
        Some("cancelled") => "31",
        _ => "37",
    }
}

fn class_name(record: &Value) -> &'static str {
    match record["classification"].as_str() {
        Some("work") => "업무",
        Some("personal") => "개인",
        _ => "미분류",
    }
}

fn row(width: usize, record: Option<&Value>, selected: bool) -> String {
    let separator = if width >= 36 { " | " } else { "|" };
    let space = width.saturating_sub(2 + 3 * separator.len());
    // Never distribute surplus columns among the three fixed fields.
    let [number, class, state] = match space {
        24.. => [7, 6, 9],
        19.. => [5, 4, 6],
        16.. => [4, 4, 4],
        _ => [space / 4; 3],
    };
    let title = space - number - class - state;
    let widths = [number, class, state, title];
    let mut fields = match record {
        Some(item) => [format!("#{}", item["id"]), class_name(item).to_owned(),
            status(item).to_owned(), caption(item).to_owned()],
        None => ["번호", "분류", "상태", "제목"].map(str::to_owned),
    };
    for (field, size) in fields.iter_mut().zip(widths) {
        *field = cell(field, size);
    }
    let marker = if selected { "▶ " } else { "  " };
    if width < 5 {
        let text = cell(marker, width);
        return if record.is_none() { styled(&text, HEADING, "1;4") } else { text };
    }
    if let Some(item) = record {
        fields[2] = styled(&fields[2], state_color(item), "");
        if selected {
            for i in [0, 1, 3] { fields[i] = styled(&fields[i], SELECTED, "1;4"); }
        }
        format!("{marker}{}", fields.join(separator))
    } else {
        styled(&format!("{marker}{}", fields.join(separator)), HEADING, "1;4")
    }
}

fn list_row(record: &Value, width: usize, selected: bool) -> String {
    row(width, Some(record), selected)
}

fn list_heading(width: usize) -> String { row(width, None, false) }

fn empty_message(task: &Value) -> &str {
    if ready(task) { "표시할 최상위 작업 없음" }
    else if task["state"] == "loading" { "작업 큐 조회 중" }
    else if task["state"] == "unconnected" { "작업 큐 연결 미확인" }
    else { "작업 큐 조회 실패" }
}

pub fn render_bar(output: &mut [Vec<u8>], width: u16, task: &Value, list: &List) -> Result<()> {
    // The caller already reserved both footer lines.
    let (width, height) = (usize::from(width), output.len().min(1 + BAR_TASK_ROWS));
    if height == 0 { return Ok(()); }
    let rows = roots(task, list.filter);
    output[0] = if height == 1 && rows.is_empty() {
        plain(empty_message(task), width)
    } else {
        list_heading(width)
    }.into_bytes();
    if height > 1 && rows.is_empty() {
        output[1] = plain(empty_message(task), width).into_bytes();
    }
    let capacity = height - 1;
    // A taller pane or a shorter queue can leave a partial page at the old offset.
    let top = list.visible_top(&rows, capacity).min(rows.len().saturating_sub(capacity));
    for (output, record) in output[1..height].iter_mut().zip(rows.into_iter().skip(top)) {
        *output = list_row(record, width, list.selected == id(record)).into_bytes();
    }
    Ok(())
}

pub enum BarInput { Ignore, Move { up: bool }, Open, Exit, ResetEmpty, Refresh }

// Only normalize committed keys in these two lists, never prefix bindings or text input.
fn list_key(event: &Event) -> Option<KeyCode> {
    let Event::Key(key) = event else { return None };
    if !key.modifiers.is_empty() || key.kind == KeyEventKind::Release { return None; }
    match key.code {
        KeyCode::Down | KeyCode::Char('j' | 'ㅓ' | '\u{1165}') => Some(KeyCode::Down),
        KeyCode::Up | KeyCode::Char('k' | 'ㅏ' | '\u{1161}') => Some(KeyCode::Up),
        code if key.kind == KeyEventKind::Press => Some(code),
        _ => None,
    }
}

pub fn bar_input(event: &Event) -> BarInput {
    if matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press
        && key.modifiers == event::KeyModifiers::CONTROL && key.code == KeyCode::Char('r')) {
        return BarInput::Refresh;
    }
    match list_key(event) {
        Some(KeyCode::Up) => BarInput::Move { up: true },
        Some(KeyCode::Down) => BarInput::Move { up: false },
        Some(KeyCode::Enter) => BarInput::Open,
        Some(KeyCode::Char('f')) => BarInput::ResetEmpty,
        Some(KeyCode::Char('q') | KeyCode::Esc) => BarInput::Exit,
        _ => BarInput::Ignore,
    }
}

pub fn move_bar(task: &Value, list: &mut List, up: bool, height: u16) {
    let rows = roots(task, list.filter);
    let capacity = usize::from(height).saturating_sub(BAR_FIXED_ROWS).min(BAR_TASK_ROWS);
    list.move_selection(&rows, up, capacity);
}

struct SocketDir(PathBuf);

impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("state"));
        let _ = fs::remove_dir(&self.0);
    }
}

pub struct Popup {
    socket: UnixStream,
    selection: Receiver<List>,
}

impl Drop for Popup {
    fn drop(&mut self) { let _ = self.socket.shutdown(Shutdown::Both); }
}

impl Popup {
    pub fn open(pane: &str, task: &Value, list: &List) -> Result<Option<Self>> {
        if list.position(&roots(task, list.filter)).is_none() { return Ok(None); }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = Path::new("/tmp").join(format!("vibe-queue-{}-{stamp:x}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&dir)?;
        let dir = SocketDir(dir);
        let path = dir.0.join("state");
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let packet = json!({"task": popup_snapshot(task), "list":list.packet()}).to_string();
        if packet.len() as u64 >= SNAPSHOT_LIMIT { return Err("작업 상세 스냅샷 크기 초과".into()); }
        let own = rpc("pane.get", json!({"pane_id":pane}))?;
        let params = popup_params(pane, &own["pane"], &path)
            .ok_or("하단 pane 포커스 미확인")?;
        rpc_timeout("plugin.pane.open", params, Duration::from_secs(1))?;
        let deadline = Instant::now() + Duration::from_millis(400);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        };
        drop(dir);
        Self::connected(stream, packet).map(Some)
    }

    fn connected(stream: UnixStream, packet: String) -> Result<Self> {
        // On macOS accept can inherit the listener's nonblocking mode.
        // Only the worker waits for selection changes; Drop wakes it on HUD exit.
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        let (sender, selection) = mpsc::channel();
        let mut peer = stream.try_clone()?;
        thread::spawn(move || {
            if writeln!(peer, "{packet}").is_err() { return; }
            let mut reader = BufReader::new(peer);
            loop {
                let mut line = String::new();
                let Ok(length) = (&mut reader).take(128).read_line(&mut line) else { break };
                if length == 0 || !line.ends_with('\n') { break; }
                let Ok(packet) = serde_json::from_str::<Value>(&line) else { break };
                let Some(list) = List::decode(&packet) else { break };
                if sender.send(list).is_err() { break; }
            }
        });
        Ok(Self { socket: stream, selection })
    }

    pub fn sync(&self, list: &mut List) -> bool {
        loop {
            match self.selection.try_recv() {
                Ok(state) => *list = state,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }
}

fn popup_params(pane: &str, info: &Value, path: &Path) -> Option<Value> {
    // Herdr popups target the active pane and reject explicit split/tab targets.
    if info["pane_id"] != pane || info["focused"] != true || !info["agent"].is_null()
        || info["workspace_id"].as_str()?.is_empty() || info["tab_id"].as_str()?.is_empty() {
        return None;
    }
    let mut env = json!({(POPUP_SOCKET):path});
    if std::env::var_os("NO_COLOR").is_some() { env["NO_COLOR"] = json!("1"); }
    Some(json!({
        "plugin_id":"vibe.top-alert", "entrypoint":"tui", "placement":"popup", "focus":true,
        "width":"100%", "height":"90%", "env":env
    }))
}

fn popup_click(row: u16, column: u16, split: usize, body: usize, top: usize) -> Option<usize> {
    (usize::from(column) < split && row > 0 && usize::from(row) <= body)
        .then(|| top + usize::from(row) - 1)
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

// Project only the public labels/statuses. Never send definitions' instructions,
// completion evidence, credentials or the full request to the popup.
fn workflow(record: &Value) -> Option<Value> {
    let business = !record["business_workflow"].is_null();
    let request = &record["request_data"];
    let execution = &request["execution"];
    let definition = if business { &record["business_workflow"] } else { &request["definition"] };
    let name = nonempty(&definition["definition_id"])?;
    let version = definition["version"].as_u64().filter(|v| *v > 0)?;
    let stages = definition["stages"].as_array().filter(|s| !s.is_empty())?;
    let current = if business {
        let stage = &record["business_current_stage"];
        if !matches_definition(stage, name, version)
            || (!stage["evidence"]["request_id"].is_null() && stage["evidence"]["request_id"] != record["id"]) {
            return None;
        }
        &stage["id"]
    } else {
        if execution["definition_id"] != name || execution["definition_version"] != version {
            return None;
        }
        &execution["current_stage"]
    };
    let mut ids = std::collections::HashSet::new();
    let mut tokens = Vec::new();
    let mut focus = None;
    let mut current_label = String::new();
    let mut current_status = None;
    for (index, stage) in stages.iter().enumerate() {
        let key = nonempty(&stage["id"])?;
        if !ids.insert(key) { return None; }
        let label = nonempty(&stage["label"]).unwrap_or(key);
        let active = current == key;
        if active {
            focus = Some(index);
            current_label = format!("{label} {}/{}", index + 1, stages.len());
            if business {
                let stage = &record["business_current_stage"];
                if stage["current_position"].as_u64().is_some_and(|n| n != (index + 1) as u64)
                    || stage["total_stages"].as_u64().is_some_and(|n| n != stages.len() as u64) {
                    return None;
                }
                current_status = nonempty(&stage["state"]);
            }
        }
        let confirmed = if business {
            let mut matches = record["business_stage_statuses"].as_array().into_iter().flatten()
                .filter(|entry| entry["id"] == key);
            let entry = matches.next();
            let unique = matches.next().is_none();
            if active && (!unique || entry.is_some_and(|e| !matches_definition(e, name, version))) {
                return None;
            }
            let state = entry.filter(|e| unique && matches_definition(e, name, version)
                && e["derived_from_current_position"] != true).and_then(|e| nonempty(&e["status"]));
            if active { current_status = state.or(current_status); }
            state == Some("completed")
        } else {
            execution["completed_stages"].as_array().is_some_and(|done| done.contains(&stage["id"]))
        };
        if active && confirmed { current_status = Some("completed"); }
        let mark = match (active, confirmed) {
            (true, true) => "▶✓", (true, false) => "▶", (false, true) => "✓", _ => "?",
        };
        tokens.push(format!("{mark} {}", plain(label, usize::MAX)));
    }
    let kind = if business { "업무" } else { "실행" };
    let stage = if focus.is_none() {
        if nonempty(current).is_some() { "정의 불일치".to_owned() } else { "현재 단계 미확인".to_owned() }
    } else {
        let state = match current_status {
            Some("completed") => "완료", Some("in_progress" | "running") => "진행 중",
            Some("queued" | "pending") => "대기", Some("failed") => "실패",
            Some(value) => value, None => "상태 미확인",
        };
        format!("{current_label} · {state}")
    };
    let when = if business { &record["business_current_stage"]["evidence"]["recorded_at"] }
        else { &execution["updated_at"] };
    Some(json!({"name":format!("{kind} 정의  {name} v{version}"), "tokens":tokens, "focus":focus,
        "stage":stage, "recorded_at":when}))
}

fn matches_definition(value: &Value, name: &str, version: u64) -> bool {
    (value["definition_id"].is_null() || value["definition_id"] == name)
        && (value["definition_version"].is_null() || value["definition_version"] == version)
}

fn projected_flow(record: &Value) -> Value {
    if let Some(flow) = workflow(record) { return flow; }
    let request = &record["request_data"];
    let business = !record["business_workflow"].is_null();
    let definition = if business { &record["business_workflow"] } else { &request["definition"] };
    let Some(name) = nonempty(&definition["definition_id"]) else { return Value::Null; };
    let Some(version) = definition["version"].as_u64().filter(|n| *n > 0) else { return Value::Null; };
    let stage = if !business && request["execution"].is_null() { "현재 단계 미확인" }
        else { "정의 불일치" };
    json!({"name":format!("{name} v{version}"), "stage":stage})
}

fn flow_line(flow: &Value, width: usize) -> String {
    let Some(stages) = flow["tokens"].as_array().filter(|s| !s.is_empty()) else {
        return plain(nonempty(&flow["stage"]).unwrap_or("단계 정의 미확인"), width);
    };
    let labels = stages.iter().filter_map(Value::as_str).collect::<Vec<_>>();
    let Some(center) = flow["focus"].as_u64().map(|i| i as usize).filter(|i| *i < labels.len()) else {
        return plain(&format!("현재 미확인 · {}", labels.join(" → ")), width);
    };
    let (mut left, mut right) = (0, labels.len());
    loop {
        let prefix = if left > 0 { "… " } else { "" };
        let suffix = if right < labels.len() { " …" } else { "" };
        let text = format!("{prefix}{}{suffix}", labels[left..right].join(" → "));
        if text.width() <= width { return text; }
        if right - left == 1 { return plain(labels[center], width); }
        if center - left >= right - center { left += 1; } else { right -= 1; }
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    // Break at the last space when possible so identifiers and words stay whole; fall back to
    // characters for long unbroken tokens. Spaces move to the next line, so concatenation is lossless.
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let clean = plain(&paragraph.replace('\t', "    "), usize::MAX);
        let (mut start, mut used, mut space) = (0, 0, None::<usize>);
        for (index, ch) in clean.char_indices() {
            let size = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            while used + size > width && index > start {
                match space.filter(|at| *at > start) {
                    Some(at) => { lines.push(clean[start..at].to_owned()); start = at; used = clean[start..index].width(); }
                    None => { lines.push(clean[start..index].to_owned()); start = index; used = 0; }
                }
                space = None;
            }
            if ch == ' ' && index > start { space = Some(index); }
            used += size;
        }
        lines.push(clean[start..].to_owned());
    }
    lines
}

fn execution_label(record: &Value) -> &str {
    match nonempty(&record["execution_status"]) {
        Some("queued") => "대기", Some("running") => "실행 중", Some("done") => "완료",
        Some("failed") => "실패", Some("cancelled") => "취소", Some(s) => s, None => "미확인",
    }
}

fn result_for<'a>(results: Option<&'a Value>, row: &Value) -> Option<&'a Value> {
    let key = id(row)?;
    results?.get(key.to_string())?.as_array()?.iter().find(|item|
        item["queue_id"].is_null() || item["queue_id"] == key)
}

// Results use Unix nanoseconds. Queue evidence can have an unzoned calendar time.
// Retain that ambiguity instead of silently treating a local time as UTC.
fn timestamp(value: &Value) -> Option<(i128, bool)> {
    const NS: i128 = 1_000_000_000;
    if let Some(n) = value.as_u64().or_else(|| value.as_str()?.parse::<u64>().ok()) {
        let factor = match n.to_string().len() {
            10 => NS, 13 => 1_000_000, 16 => 1_000, 19 => 1, _ => return None,
        };
        return Some((i128::from(n) * factor, true));
    }
    static ISO: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let parts = ISO.get_or_init(|| regex::Regex::new(
        r"^([0-9]{4})-(\d\d)-(\d\d)[T ](\d\d):(\d\d):(\d\d)(?:\.(\d{1,9}))?(Z|[+-]\d\d:\d\d)?$"
    ).unwrap()).captures(value.as_str()?)?;
    let number = |i: usize| parts.get(i)?.as_str().parse::<i128>().ok();
    let (year, month, day) = (number(1)?, number(2)?, number(3)?);
    let (hour, minute, second) = (number(4)?, number(5)?, number(6)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if year < 1970 || !(1..=12).contains(&month) || day == 0 || day > months[month as usize - 1]
        || hour >= 24 || minute >= 60 || second >= 60 { return None; }
    let leap_days = |y: i128| y / 4 - y / 100 + y / 400;
    let days = (year - 1970) * 365 + leap_days(year - 1) - leap_days(1969)
        + months[..month as usize - 1].iter().sum::<i128>() + day - 1;
    let fraction = parts.get(7).map(|v| v.as_str()).unwrap_or("");
    let ns = format!("{fraction:0<9}").parse::<i128>().ok()?;
    let zone = parts.get(8).map(|v| v.as_str());
    let offset = match zone {
        None | Some("Z") => 0,
        Some(z) => {
            let h = z.get(1..3)?.parse::<i128>().ok()?;
            let m = z.get(4..6)?.parse::<i128>().ok()?;
            if h > 14 || m >= 60 { return None; }
            (h * 60 + m) * if z.starts_with('-') { -60 } else { 60 }
        }
    };
    Some((((days * 24 + hour) * 3600 + minute * 60 + second - offset) * NS + ns, zone.is_some()))
}

fn freshness(row: &Value, latest: Option<&Value>) -> &'static str {
    let unknown = "단계 최신성 미확인";
    let Some((stage, zoned)) = timestamp(&row["flow"]["recorded_at"]) else { return unknown; };
    let Some(result) = latest else { return unknown; };
    let newest = [&result["created_at"], &result["revised_at"]].into_iter()
        .filter_map(timestamp).max();
    let Some((when, result_zoned)) = newest else { return unknown; };
    let uncertainty = if zoned == result_zoned { 0 } else { 14 * 3600 * 1_000_000_000_i128 };
    if when > stage + uncertainty { "단계 최신성 미확인 · 후속 결과 있음" }
    else if when > stage - uncertainty { unknown }
    else { "단계 기록 기준" }
}

fn child_lines(lines: &mut Vec<String>, children: &[&Value], width: usize, results: Option<&Value>) {
    let headers = ["번호", "제목", "업무 상태", "정의·판본", "현재 단계", "실행 상태", "최신성"];
    let number = children.iter().map(|r| r["id"].to_string().len()+1).max().unwrap_or(0).max(4);
    let fixed = number + 9 + 9 + 6 * 3;
    let table = width >= fixed + 40;
    let available = width.saturating_sub(fixed);
    let quarter = available / 4;
    let sizes = [number, available - quarter * 3, 9, quarter, quarter, 9, quarter];
    let append = |lines: &mut Vec<String>, values: [&str; 7]| {
        let cells = std::array::from_fn::<_, 7, _>(|i| wrap(values[i], sizes[i]));
        for row in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
            lines.push((0..7).map(|i| cell(cells[i].get(row).map_or("", String::as_str), sizes[i]))
                .collect::<Vec<_>>().join(" │ "));
        }
    };
    if table { append(lines, headers); }
    for item in children {
        let key = format!("#{}", item["id"]);
        let fields = [key.as_str(), caption(item), status(item),
            nonempty(&item["flow"]["name"]).unwrap_or("단계 정의 미확인"),
            nonempty(&item["flow"]["stage"]).unwrap_or("현재 단계 미확인"),
            execution_label(item), freshness(item, result_for(results, item))];
        if table { append(lines, fields); continue; }
        // Keep all seven fields on narrow terminals, even for a single child.
        lines.extend(wrap(&format!("{} {}", fields[0], fields[1]), width));
        let separator = if width >= 35 { " │ " } else { " · " };
        lines.extend(wrap(&format!("업무 상태 {}{separator}실행 상태 {}", fields[2], fields[5]), width));
        lines.extend(wrap(&format!("{} · {}", fields[3], fields[4]), width));
        lines.extend(wrap(fields[6], width));
    }
}

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn issue_id(text: &str) -> Option<String> {
    static KEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    KEY.get_or_init(|| regex::Regex::new(r"(?i)\b[a-z][a-z0-9_]*-[0-9]+\b|#[0-9]+\b").unwrap())
        .find(text).map(|m| m.as_str().to_ascii_uppercase())
}

const DEFAULT_NEXT: &str = "요청의 기존 요구·계획·승인 범위를 확인";
const SUMMARY_LINES: usize = 6;
const TODO_MARK: [(&str, &str); 4] = [("open", "☐"), ("doing", "◐"), ("done", "☑"), ("skipped", "⊘")];

fn closed(record: &Value) -> bool { matches!(record["business_status"].as_str(), Some("done" | "cancelled")) }

/// A result may be plain text or the queue's `{outcome, evidence}` object.
fn result_text(value: &Value) -> Option<String> {
    if let Some(text) = nonempty(value) { return Some(text.to_owned()); }
    let parts = [nonempty(&value["outcome"]), nonempty(&value["evidence"])].into_iter().flatten().collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Keep the readable part of a long field. Bracketed preservation blocks (`[실제 원천 연결]` …
/// up to the next blank line), raw JSON and `근거:` pointer lines fold away, and the rest is
/// capped at SUMMARY_LINES wrapped lines. Returns (summary, folded source lines).
fn fold(text: &str, width: usize) -> (String, usize) {
    let (mut kept, mut folded, mut in_block) = (Vec::new(), 0, false);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() { in_block = false; kept.push(""); continue; }
        if trimmed.starts_with('[') { in_block = true; }
        if in_block || trimmed.contains("{\"") || trimmed.starts_with("근거:") { folded += 1; continue; }
        kept.push(line);
    }
    while kept.last() == Some(&"") { kept.pop(); }
    // Count height at a readable width so a narrow pane does not fold a short paragraph.
    let measure = width.max(40);
    let mut summary: Vec<String> = Vec::new();
    let mut used = 0;
    for (index, line) in kept.iter().enumerate() {
        let wrapped = wrap(line, measure);
        if used + wrapped.len() > SUMMARY_LINES {
            let rest = kept[index..].iter().filter(|rest| !rest.trim().is_empty()).count();
            if used == 0 {
                // A single long first paragraph: keep its opening lines and fold the remainder.
                summary.push(format!("{}…", wrapped[..SUMMARY_LINES].concat()));
            }
            folded += rest;
            break;
        }
        used += wrapped.len();
        summary.push((*line).to_owned());
    }
    (summary.join("\n"), folded)
}

fn issue_keys(text: &str) -> Vec<String> {
    static KEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = KEY.get_or_init(|| regex::Regex::new(r#""issue_key"\s*:\s*"([A-Z][A-Z0-9]+-\d+)""#).unwrap());
    re.captures_iter(text).map(|c| c[1].to_owned()).collect()
}

fn todo_entry<'a>(todos: Option<&'a Value>, record: &Value) -> Option<&'a Value> {
    todos?.get(record["id"].to_string()).filter(|entry| entry["todos"].as_array().is_some_and(|t| !t.is_empty()))
}

/// D2: child-task progress when there are child tasks, otherwise the checklist.
fn primary_progress(record: &Value, todo: Option<&Value>) -> Option<String> {
    let children = &record["progress"];
    if children["denominator"].as_u64().is_some_and(|n| n > 0) {
        return Some(format!("{}/{}", children["numerator"].as_u64().unwrap_or(0), children["denominator"]));
    }
    let checklist = &todo?["todo_progress"];
    checklist["total"].as_u64().filter(|n| *n > 0).map(|n| format!("{}/{n}", checklist["done"].as_u64().unwrap_or(0)))
}

fn stage_text(record: &Value) -> String {
    if record["stage_pending"] == true { return "미기록".to_owned(); }
    nonempty(&record["flow"]["stage"]).unwrap_or("미기록").replace("현재 단계 미확인", "미기록")
}

fn phase_label(phase: &str) -> &str {
    match phase {
        "intake" => "접수", "requirements" => "요구 정리", "plan" => "계획", "test_design" => "설계",
        "implement" => "구현", "local_verify" => "검증", "report" => "보고", "deploy_prepare" => "배포 준비",
        "deploy" => "배포", "request_review" => "검토 요청", "requester_confirm" => "확인", other => other,
    }
}

fn detail(task: &Value, record: &Value, width: usize, results: Option<&Value>, todos: Option<&Value>,
          note: &notes::Note, expanded: bool) -> Vec<String> {
    if width < 2 { return Vec::new(); }
    // 1. Title: at most two lines unless expanded.
    let title = wrap(&format!("#{} {}", record["id"], caption(record)), width);
    let mut lines = if expanded || title.len() <= 2 { title } else {
        vec![title[0].clone(), plain(&format!("{}…", title[1..].concat()), width)]
    };
    // 2. One state line: business status, stage, primary progress. Execution moves to the auxiliary block.
    let todo = todo_entry(todos, record);
    let progress = primary_progress(record, todo).map(|p| format!(" · 진행 {p}")).unwrap_or_default();
    let state = format!("{} · 업무 상태 {} · 단계 {}{progress}", class_name(record), status(record), stage_text(record));
    lines.extend(wrap(&state, width).iter().map(|s| styled(s, state_color(record), "1")));
    // 3. Warnings, only when they apply.
    let mut warnings = Vec::new();
    if closed(record) && matches!(record["execution_status"].as_str(), Some("queued" | "running")) {
        warnings.push(format!("실행 기록 미종료 — 업무는 {}, 실행 원장 {}", status(record), execution_label(record)));
    }
    let open_todos = todo.and_then(|t| t["todos"].as_array()).map(|items| items.iter()
        .filter(|item| matches!(item["status"].as_str(), Some("open" | "doing"))).count()).unwrap_or(0);
    if todo.is_some_and(|t| t["todo_progress"]["complete"] == true) { warnings.push("체크리스트 완료 — 단계 확인 필요".to_owned()); }
    if closed(record) && open_todos > 0 { warnings.push(format!("닫히지 않은 할 일 {open_todos}건")); }
    if let (Some(note_state), Some(queue_state)) = (note.status.as_deref(), nonempty(&record["business_status"])) {
        let code = match note_state {
            "대기" => "queued", "진행 중" => "in_progress", "확인 대기" => "confirmation_wait",
            "조건 대기" => "condition_wait", "보류" => "on_hold", "완료" => "done", "취소" => "cancelled",
            other => other,
        };
        if matches!(code, "queued" | "in_progress" | "confirmation_wait" | "condition_wait" | "on_hold" | "done" | "cancelled")
            && code != queue_state {
            warnings.push("노트 상태 불일치 · 큐 상태 유지".to_owned());
        }
    }
    for warning in warnings { lines.extend(wrap(&warning, width).iter().map(|s| styled(s, "1;33", "1"))); }
    if let Some(notice) = note.notice { lines.extend(wrap(notice, width)); }

    let report = &record["user_report"];
    let goal = nonempty(&record["goal"]);
    let criteria = nonempty(&record["completion_criteria"]);
    let next = nonempty(&report["next_action"]).filter(|text| text.trim() != DEFAULT_NEXT);
    let mut seen = std::collections::HashSet::from([normalized(caption(record))]);
    let mut issues = std::collections::HashSet::new();
    let mut sections: Vec<(&'static str, Vec<(String, bool)>)> = Vec::new();
    // `dedupe` names the original text to deduplicate on (a summary is keyed by its original).
    let mut add = |sections: &mut Vec<(&'static str, Vec<(String, bool)>)>, label: &'static str, text: &str, dedupe: Option<&str>| {
        if normalized(text).is_empty() { return false; }
        if let Some(original) = dedupe { if !seen.insert(normalized(original)) { return false; } }
        if label == "이슈" && issue_id(text).is_some_and(|id| !issues.insert(id)) { return false; }
        match sections.iter_mut().find(|(name, _)| *name == label) {
            Some((_, entries)) => entries.push((text.to_owned(), false)),
            None => sections.push((label, vec![(text.to_owned(), false)])),
        }
        true
    };
    // 4. Checklist.
    if let Some(items) = todo.and_then(|t| t["todos"].as_array()) {
        for item in items {
            let mark = TODO_MARK.iter().find(|(s, _)| item["status"] == *s).map(|(_, m)| *m).unwrap_or("?");
            let memo = nonempty(&item["memo"]).map(|m| format!(" — {}", m.lines().next().unwrap_or(""))).unwrap_or_default();
            add(&mut sections, "해야 할 일", &format!("{mark} {}{memo}", nonempty(&item["title"]).unwrap_or("")), None);
        }
    }
    // 5. Next action for open work; the recorded result for closed work.
    if closed(record) {
        if let Some(text) = result_text(&record["result"]) { add(&mut sections, "결과", &text, Some(&text)); }
    } else {
        let mut needs_next = true;
        if let Some(value) = next { needs_next = !add(&mut sections, "다음 행동", value, Some(value)); }
        for value in &note.todo {
            if add(&mut sections, if needs_next { "다음 행동" } else { "열린 TODO" }, value, Some(value)) { needs_next = false; }
        }
    }
    // 6. Recent results.
    if let Some(summary) = result_for(results, record).and_then(|v| nonempty(&v["summary"])) {
        add(&mut sections, "최근 결과", summary, Some(summary));
    }
    if let Some(value) = nonempty(&report["user_reported_current_progress"]) { add(&mut sections, "진행", value, Some(value)); }
    for value in note.history.iter().take(3) { add(&mut sections, "최근 진행", value, Some(value)); }
    // 7. Goal and completion condition summaries; long originals fold.
    let mut folded_total = 0;
    for (label, value) in [("목표", goal), ("완료 조건", criteria), ("상세", nonempty(&report["current_description"]))] {
        let Some(value) = value else { continue };
        let (summary, folded) = if expanded { (value.to_owned(), 0) } else { fold(value, width) };
        if !summary.trim().is_empty() && add(&mut sections, label, &summary, Some(value)) { folded_total += folded; }
    }
    for (i, value) in note.overview.iter().enumerate() {
        add(&mut sections, if goal.is_none() && i == 0 { "목표" } else { "개요" }, value, Some(value));
    }
    for value in &note.checks {
        add(&mut sections, if criteria.is_none() { "완료 조건 · 확인 항목" } else { "확인 항목" }, value, Some(value));
    }
    // 8. Links: issue keys only, never the raw source JSON.
    if let Some(value) = nonempty(&record["source"]["key"]).or_else(|| nonempty(&record["source"]["identifier"])) {
        add(&mut sections, "이슈", value, Some(value));
    }
    for key in goal.map(issue_keys).unwrap_or_default() { add(&mut sections, "이슈", &key, Some(&key)); }
    for value in &note.issues { add(&mut sections, "이슈", value, Some(value)); }

    let draw = |lines: &mut Vec<String>, label: &str, entries: &[(String, bool)]| {
        lines.push("─".repeat(width));
        lines.extend(wrap(label, width).iter().map(|s| styled(s, "1;36", "1")));
        for (text, _) in entries { lines.extend(wrap(text, width)); }
    };
    let order = ["해야 할 일", "결과", "다음 행동", "열린 TODO", "최근 결과", "진행", "최근 진행",
                 "목표", "완료 조건", "상세", "개요", "완료 조건 · 확인 항목", "확인 항목"];
    for name in order {
        if let Some((label, entries)) = sections.iter().find(|(n, _)| *n == name) { draw(&mut lines, label, entries); }
    }
    if folded_total > 0 { lines.extend(wrap(&format!("원문 접힘 · {folded_total}줄 · o 펼치기"), width).iter().map(|s| styled(s, "2", "2"))); }
    let children = children_of(task, record);
    if !children.is_empty() {
        lines.push("─".repeat(width));
        lines.extend(wrap("하위 작업", width));
        child_lines(&mut lines, &children, width, results);
    }
    if let Some((label, entries)) = sections.iter().find(|(n, _)| *n == "이슈") { draw(&mut lines, label, entries); }
    // 9. Auxiliary block: execution record, timestamps, raw stage reason.
    if expanded {
        lines.push("─".repeat(width));
        lines.extend(wrap("보조 정보", width).iter().map(|s| styled(s, "1;36", "1")));
        let phase = nonempty(&record["phase"]).map(|p| format!(" · 실행 단계 {}", phase_label(p))).unwrap_or_default();
        lines.extend(wrap(&format!("실행 상태 {}{phase}", execution_label(record)), width));
        if let Some(name) = nonempty(&record["flow"]["name"]) { lines.extend(wrap(&format!("업무 정의 {name}"), width)); }
        lines.extend(wrap(freshness(record, result_for(results, record)), width));
        for (key, label) in [("received_at", "접수"), ("updated_at", "수정"), ("finished_at", "실행 종료")] {
            if let Some(text) = nonempty(&record[key]) { lines.extend(wrap(&format!("{label}  {text}"), width)); }
        }
        if let Some(reason) = nonempty(&record["reason"]) { lines.extend(wrap(&format!("단계 근거  {reason}"), width)); }
    } else {
        lines.extend(wrap("o 펼치기 · 원문·실행 기록·시각·단계 근거", width).iter().map(|s| styled(s, "2", "2")));
    }
    lines
}

#[cfg(test)]
fn detail_lines(task: &Value, selected: Option<i64>, width: usize, results: Option<&Value>) -> Vec<String> {
    roots(task, 0).into_iter().find(|row| id(row) == selected)
        .map(|row| detail(task, row, width, results, None, &notes::Note::default(), false)).unwrap_or_default()
}

fn popup_snapshot(task: &Value) -> Value {
    let rows = records(task).map(|record| json!({
        "id": record["id"], "classification": record["classification"], "text": record["text"],
        "business_status": record["business_status"], "business_status_label": record["business_status_label"],
        "flow": projected_flow(record), "reason":record["business_current_stage"]["reason"].as_str(),
        "execution_status":record["execution_status"], "phase":record["phase"],
        "received_at":record["received_at"], "updated_at":record["updated_at"],
        "parent_queue_id": record["parent_queue_id"],
        "source_parent_queue_id": record["source_parent_queue_id"],
        "parent_link": {"parent_queue_id": record["parent_link"]["parent_queue_id"],
            "child_queue_id":record["parent_link"]["child_queue_id"]},
        "display_parent_queue_id": record["display_parent_queue_id"],
        "display_parent_hidden": record["display_parent_hidden"], "display_depth":record["display_depth"],
        "note_path": if is_root(record) { record["request_data"]["note_path"].as_str() } else { None },
        "source": {"kind": record["source"]["kind"], "key":record["source"]["key"],
            "identifier":record["source"]["identifier"]},
        "goal": nonempty(&record["goal"]).or_else(|| nonempty(&record["request_data"]["goal"])),
        "completion_criteria":nonempty(&record["completion_criteria"])
            .or_else(|| nonempty(&record["request_data"]["completion_criteria"])),
        "result":record["result"].clone(), "progress":record["progress"].clone(),
        "stage_pending":record["business_current_stage"]["state"] == "pending_evidence",
        "finished_at":record["finished_at"],
        "user_report": {
            "current_description": record["user_report"]["current_description"],
            "user_reported_current_progress":record["user_report"]["user_reported_current_progress"],
            "next_action": nonempty(&record["user_report"]["next_action"])
                .or_else(|| nonempty(&record["next_action"]))
                .or_else(|| nonempty(&record["request_data"]["next_action"])),
        },
    })).collect::<Vec<_>>();
    json!({"state":task["state"], "queue_api":task["queue_api"], "records":rows})
}

type Lookup = (Option<Value>, Option<Value>);

fn lookup_results(task: &Value) -> Receiver<Lookup> {
    // One read per popup, including direct children for stage freshness.
    let roots = roots(task, 0);
    let classes = roots.iter().filter_map(|row| Some((id(row)?, &row["classification"])))
        .collect::<std::collections::HashMap<_, _>>();
    let children = records(task).filter(|row| direct_parent(row)
        .and_then(|key| classes.get(&key)).is_some_and(|class| **class == row["classification"]));
    let ids = roots.iter().copied().chain(children)
        .filter_map(id).map(|id| id.to_string()).collect::<Vec<_>>();
    let cli = task["queue_api"]["source_cli"].as_str().filter(|path| Path::new(path).is_absolute())
        .map(str::to_owned);
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let read = |command: [&str; 2]| {
            let mut args = command.to_vec();
            args.extend(ids.iter().map(String::as_str));
            cli.as_ref().filter(|_| !ids.is_empty()).and_then(|cli| {
                let raw = super::run(cli, &args, Duration::from_secs(2)).ok()?;
                let packet = serde_json::from_str::<Value>(&raw).ok()?;
                packet["result"]["items"].as_object()?;
                Some(packet["result"]["items"].clone())
            })
        };
        // Results first (existing contract), then this task's checklist; either may be absent.
        let results = read(["results", "by-task"]);
        let todos = read(["todo", "list"]);
        let _ = sender.send((results, todos));
    });
    receiver
}

pub fn popup(path: PathBuf) -> Result<()> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut packet = String::new();
    BufReader::new((&stream).take(SNAPSHOT_LIMIT)).read_line(&mut packet)?;
    let packet: Value = serde_json::from_str(&packet)?;
    let task = &packet["task"];
    let mut list = List::decode(&packet["list"]).ok_or("작업 상세 선택 미확인")?;
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(Some(Duration::from_millis(200)))?;
    // EOF revokes the frozen snapshot when the originating HUD exits.
    let mut peer = stream.try_clone()?;
    let (sender, alive) = mpsc::channel::<()>();
    thread::spawn(move || { let _ = peer.read(&mut [0]); drop(sender); });
    let _screen = super::Screen::open()?;
    let lookup = lookup_results(task);
    let mut results = None;
    let mut todos = None;
    let mut expanded = false;
    let mut lookup_failed = false;
    let mut notes = notes::Cache::new(crate::home());
    let mut output = io::stdout();
    let mut frame = ViewFrame::default();
    loop {
        if let Err(TryRecvError::Disconnected) = alive.try_recv() { break; }
        let (width, height) = terminal::size()?;
        let (columns, rows) = (usize::from(width), usize::from(height));
        let split = (columns * 2 / 5).max(31.min(columns / 2));
        let body = rows.saturating_sub(2);
        let items = roots(task, list.filter);
        let top = list.visible_top(&items, body);
        let right = columns.saturating_sub(split + 1);
        let selected = list.position(&items).map(|index| items[index]);
        let note = notes.select(task, selected);
        let mut details = selected.map(|row| detail(task, row, right, results.as_ref(), todos.as_ref(), note, expanded))
            .unwrap_or_default();
        if lookup_failed && !details.is_empty() { details.extend(wrap("결과 조회 미확인", right)); }
        list.detail_top = list.detail_top.min(details.len().saturating_sub(body));
        let mut lines = vec![Vec::new(); rows];
        if rows > 0 {
            lines[0] = list_heading(split).into_bytes();
            if split < columns {
                queue!(lines[0], cursor::MoveToColumn(split as u16))?;
                let flow = list.position(&items).map(|index| flow_line(&items[index]["flow"], right))
                    .unwrap_or_default();
                write!(lines[0], "│{}", styled(&flow, "1;36", "1"))?;
            }
        }
        for (index, line) in lines.iter_mut().skip(1).take(body).enumerate() {
            if let Some(record) = items.get(top + index) {
                line.extend(list_row(record, split, id(record) == list.selected).as_bytes());
            } else if index == 0 && items.is_empty() { line.extend(plain(empty_message(task), split).as_bytes()); }
            if split < columns {
                queue!(line, cursor::MoveToColumn(split as u16))?;
                write!(line, "│{}", details.get(index + list.detail_top).map(String::as_str).unwrap_or(""))?;
            }
        }
        if rows > 1 {
            lines[rows - 1] = plain(&format!("{} · ▶ 선택 · f 분류 · ↓ j/ㅓ · ↑ k/ㅏ · ←→ 상세 스크롤 · o 펼치기 · Esc 닫기", FILTERS[list.filter].0), columns).into_bytes();
        }
        frame.paint(&mut output, width, lines)?;
        let mut received = false;
        while !event::poll(Duration::from_millis(200))? {
            if let Err(TryRecvError::Disconnected) = alive.try_recv() { return Ok(()); }
            if let Ok((items, checklist)) = lookup.try_recv() {
                lookup_failed = items.is_none();
                results = items;
                todos = checklist;
                received = true;
                break;
            }
        }
        if received { continue; }
        let before = list.clone();
        let input = event::read()?;
        match input {
            Event::Key(_) => match list_key(&input) {
                Some(KeyCode::Esc | KeyCode::Char('q')) => break,
                Some(KeyCode::Up) => list.move_selection(&items, true, body),
                Some(KeyCode::Down) => list.move_selection(&items, false, body),
                Some(KeyCode::Left) => list.detail_top = list.detail_top.saturating_sub(1),
                Some(KeyCode::Right) => list.detail_top = (list.detail_top + 1).min(details.len().saturating_sub(body)),
                Some(KeyCode::Char('f')) => list.next_filter(task, body),
                Some(KeyCode::Char('o' | 'ㅐ')) => { expanded = !expanded; list.detail_top = 0; }
                _ => {}
            },
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && terminal::size()? == (width, height) => {
                if let Some(index) = popup_click(mouse.row, mouse.column, split, body, top) {
                    list.select(&items, index, body);
                }
            }
            _ => {}
        }
        if before != list { writeln!(stream, "{}", list.packet())?; }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, KeyModifiers, MouseEvent};

    fn snapshot() -> Value {
        json!({"state":"observed","queue_api":{"api_ready":true,"api_version":"queue/v1"},
            "records":[
                {"id":7,"text":"업무 제목","classification":"work","business_status_label":"진행 중"},
                {"id":8,"text":"하위 작업","classification":"work","parent_queue_id":7},
                {"id":3,"text":"개인 제목","classification":"personal"},
                {"id":9,"text":"원천 하위","classification":"work","source":{"kind":"subtask"}},
                {"id":2,"text":"분류 대기"},
            ]})
    }

    #[test]
    fn api_order_and_source_hierarchy_survive_filters() {
        let task = snapshot();
        assert_eq!(roots(&task, 0).into_iter().filter_map(id).collect::<Vec<_>>(), [7, 3, 2]);
        assert_eq!(id(roots(&task, 1)[0]), Some(7));
        assert_eq!(id(roots(&task, 2)[0]), Some(3));
        assert!(detail_lines(&task, Some(7), 60, None).iter().any(|line| line.contains("#8 하위 작업")));
        assert!(!detail_lines(&task, Some(3), 60, None).iter().any(|line| line.contains("#8")));
    }

    #[test]
    fn six_rows_01_only_available_roots_in_server_order() {
        let mut task = snapshot();
        for count in [0, 1, 5, 6, 7] {
            let order = [42, 14, 31, 28, 65, 12, 91];
            let mut items = vec![json!({"id":99,"parent_queue_id":42,"text":"하위"})];
            for key in &order[..count] {
                items.push(json!({"id":key,"text":"작업","urgent":*key == 91}));
            }
            task["records"] = json!(items);
            let mut lines = vec![Vec::new(); 10];
            render_bar(&mut lines, 72, &task, &List::default()).unwrap();
            assert!(String::from_utf8_lossy(&lines[0]).contains("번호"));
            if count == 0 {
                assert!(String::from_utf8_lossy(&lines[1]).contains("표시할 최상위 작업 없음"));
                assert!(lines[2..].iter().all(Vec::is_empty));
                continue;
            }
            let expected = &order[..count.min(6)];
            for (line, key) in lines[1..].iter().zip(expected) {
                assert!(String::from_utf8_lossy(line).contains(&format!("#{key} ")));
            }
            assert!(lines[1 + expected.len()..].iter().all(Vec::is_empty));
        }
    }

    #[test]
    fn six_rows_02_scroll_on_seventh_and_refill_after_resize() {
        let mut task = snapshot();
        task["records"] = Value::Array((1..=8).map(|id| json!({"id":id,"text":"작업"})).collect());
        let mut list = List::default();
        for (selected, top) in [(1,0), (2,0), (3,0), (4,0), (5,0), (6,0), (7,1), (8,2), (8,2)] {
            move_bar(&task, &mut list, false, 9);
            assert_eq!((list.selected, list.top), (Some(selected), top));
        }
        move_bar(&task, &mut list, true, 6);
        assert_eq!((list.selected, list.top), (Some(7), 4));
        let mut lines = vec![Vec::new(); 7];
        render_bar(&mut lines, 72, &task, &list).unwrap();
        for (line, key) in lines[1..].iter().zip(3..=8) {
            assert!(String::from_utf8_lossy(line).contains(&format!("#{key} ")));
        }
        assert!(String::from_utf8_lossy(&lines[5]).contains('▶'));
    }

    #[test]
    fn narrow_rows_and_empty_vs_failed() {
        let task = snapshot();
        let mut empty = task.clone();
        empty["records"] = json!([]);
        assert_eq!(empty_message(&empty), "표시할 최상위 작업 없음");
        empty["queue_api"]["api_ready"] = json!(false);
        assert_eq!(empty_message(&empty), "작업 큐 조회 실패");
        for width in [1, 8, 24, 38, 84, 172] {
            let mut rows = vec![Vec::new(); 4];
            render_bar(&mut rows, width, &task, &List::default()).unwrap();
            let rendered = rows.iter().map(|row| plain(&String::from_utf8_lossy(row), usize::MAX)).collect::<Vec<_>>();
            assert!(rendered.iter().all(|line| line.width() == usize::from(width)));
            if width >= 38 {
                for line in rendered {
                    let positions = line.match_indices('|').map(|(i, _)| line[..i].width()).collect::<Vec<_>>();
                    assert_eq!(positions, [10, 19, 31]);
                }
            }
            let header = String::from_utf8_lossy(&rows[0]);
            assert!(header.ends_with("\x1b[0m"));
            assert_eq!(header.matches('\x1b').count(), 2);
            assert!(!String::from_utf8_lossy(&rows[1]).contains(HEADING));
        }
        assert!(list_heading(84).contains("번호    | 분류   | 상태      | 제목"));
    }

    #[test]
    fn flow_uses_matching_versions_and_keeps_the_current_stage_in_view() {
        let mut task = snapshot();
        let row = &mut task["records"][0];
        row["business_workflow"] = json!({"definition_id":"custom","version":17,"stages":[
            {"id":"a","label":"검토"},{"id":"b","label":"수집"},{"id":"c","label":"계획"},
            {"id":"d","label":"점검"},{"id":"e","label":"전달"}]});
        row["business_current_stage"] = json!({"id":"c"});
        row["business_stage_statuses"] = json!([{"id":"a","status":"completed"},
            {"id":"b","status":"completed","definition_version":16}]);
        row["execution_status"] = json!("queued");
        let task = popup_snapshot(&task);
        let flow = &task["records"][0]["flow"];
        assert_eq!(flow_line(flow, 90), "✓ 검토 → ? 수집 → ▶ 계획 → ? 점검 → ? 전달");
        for width in 6..40 {
            let line = flow_line(flow, width);
            assert!(line.contains("▶ 계획") && line.width() <= width, "{line}");
        }
        let body = detail_lines(&task, Some(7), 90, None).join("\n");
        assert!(body.contains("업무 상태 진행 중 · 단계 계획 3/5"));
        let state_line = body.lines().find(|line| line.contains("업무 상태 진행 중")).unwrap();
        assert!(!state_line.contains("실행 상태"), "execution moves to the auxiliary block");
        let record = &task["records"][0];
        let expanded = detail(&task, record, 90, None, None, &notes::Note::default(), true).join("\n");
        assert!(expanded.contains("실행 상태 대기"));
        assert!(expanded.contains("custom v17"));
        assert_eq!(flow_line(&task["records"][2]["flow"], 40), "단계 정의 미확인");
        let mut row = json!({"request_data":{"definition":{"definition_id":"flow","version":2,
            "stages":[{"id":"x","label":"테스트"}]},"execution":{"definition_id":"flow",
            "definition_version":1,"current_stage":"x","completed_stages":[]}}});
        assert!(workflow(&row).is_none());
        row["request_data"]["execution"]["definition_version"] = json!(2);
        assert_eq!(flow_line(&workflow(&row).unwrap(), 30), "▶ 테스트");
        row["request_data"]["execution"]["current_stage"] = json!("y");
        assert!(flow_line(&workflow(&row).unwrap(), 30).starts_with("현재 미확인"));
    }

    #[test]
    fn paragraphs_and_repeated_children_survive_resize_without_duplicate_sections() {
        let mut task = snapshot();
        let text = "첫 줄\n\n  보존할 본문 가나다라마";
        task["records"][0]["goal"] = json!(text);
        task["records"][0]["user_report"] = json!({"current_description":text,"next_action":" "});
        task["records"][0]["completion_criteria"] = json!("확인 조건");
        task["records"][1]["text"] = json!("한글 하위 항목 긴 제목 끝");
        task["records"][3]["source_parent_queue_id"] = json!(7);
        let task = popup_snapshot(&task);
        for width in [8, 35, 80] {
            let lines = detail_lines(&task, Some(7), width, None);
            assert!(lines.iter().all(|line| plain(line, usize::MAX).width() <= width));
            let body = plain(&lines.concat(), usize::MAX);
            assert!(body.contains("첫 줄  보존할 본문 가나다라마"));
            assert_eq!(body.matches("첫 줄").count(), 1);
            assert!(lines.iter().any(String::is_empty));
            assert!(!body.contains("다음 행동") && body.contains("확인 조건"));
            assert!(body.contains("원천 하위") && body.contains("끝"));
            assert_eq!(body.contains(" │ "), width >= 35);
        }
    }

    fn panel(record: Value, todos: Option<Value>, width: usize, expanded: bool) -> String {
        let mut task = snapshot();
        task["records"] = json!([record]);
        let task = popup_snapshot(&task);
        let row = &task["records"][0];
        let lines = detail(&task, row, width, None, todos.as_ref(), &notes::Note::default(), expanded);
        assert!(lines.iter().all(|line| plain(line, usize::MAX).width() <= width), "{lines:?}");
        lines.iter().map(|line| plain(line, usize::MAX)).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn detail_p2b_01_closed_business_with_open_execution_shows_result_not_stale_next() {
        // #22: business done by the user, execution ledger still running from intake.
        let record = json!({"id":22,"classification":"work","text":"주문번호 보존건 — 아주 긴 제목이 이어져서 폭을 넘어가는 경우를 확인한다 (지시, 채널 이름까지)",
            "business_status":"done","business_status_label":"완료","execution_status":"running","phase":"intake",
            "business_current_stage":{"state":"pending_evidence","label":"현재 단계 근거 확인 대기",
                "reason":"일반 등록은 실제 업무 위치나 선행 단계 완료를 증명하지 않는다."},
            "result":{"outcome":"success","evidence":"사용자 확인 2026-12-17"},
            "request_data":{"next_action":"도원진님 암호문 수령"}});
        let body = panel(record.clone(), None, 120, false);
        assert!(body.contains("업무 상태 완료 · 단계 미기록"));
        assert!(body.contains("실행 기록 미종료 — 업무는 완료, 실행 원장 실행 중"));
        assert!(body.contains("success · 사용자 확인 2026-12-17"));
        assert!(!body.contains("도원진님"), "closed work hides the stale next action");
        assert!(!body.contains("일반 등록은"), "fixed stage notice moves to the auxiliary block");
        let narrow = panel(record, None, 40, false);
        let head = narrow.lines().position(|line| line.contains("업무 상태")).unwrap();
        assert_eq!(head, 2, "a long title is cut to two lines");
        assert!(narrow.lines().nth(1).unwrap().ends_with('…'));
        let expanded = panel(json!({"id":22,"classification":"work","text":"t","business_status":"done","business_status_label":"완료",
            "execution_status":"running","phase":"intake","business_current_stage":{"state":"pending_evidence","reason":"고정 안내"}}),
            None, 60, true);
        assert!(expanded.contains("실행 상태 실행 중 · 실행 단계 접수"));
    }

    #[test]
    fn detail_p2b_02_long_original_folds_and_issue_keys_become_links() {
        let goal = "통합 범위를 확정한다.\n\n[실제 원천 연결]\n대표 BRPT-335: {\"issue_key\":\"BRPT-335\",\"kind\":\"issue\"}\n관련 DBA-288: {\"issue_key\":\"DBA-288\"}\n\n근거: /path/HANDOFF.md:2542 / 검증판본 4b5c\n[통합 전 보존]\n아주 긴 보존 기록";
        let body = panel(json!({"id":19,"classification":"work","text":"추출","business_status":"queued","business_status_label":"대기",
            "goal":goal,"user_report":{"next_action":"요청의 기존 요구·계획·승인 범위를 확인"}}), None, 70, false);
        assert!(body.contains("통합 범위를 확정한다."));
        assert!(!body.contains("{\"issue_key\"") && !body.contains("보존 기록") && !body.contains("검증판본"));
        assert!(body.contains("원문 접힘 · 6줄 · o 펼치기"));
        assert!(body.contains("BRPT-335") && body.contains("DBA-288"));
        assert!(!body.contains("다음 행동"), "the registration default is not a next action");
        let expanded = panel(json!({"id":19,"classification":"work","text":"추출","goal":goal}), None, 70, true);
        assert!(expanded.contains("아주 긴 보존 기록"));
    }

    #[test]
    fn detail_p2b_03_checklist_progress_memo_and_flags() {
        let todos = json!({"5":{"todos":[{"id":1,"title":"API","status":"done","memo":"끝\n둘째 줄"},
            {"id":2,"title":"TUI","status":"open","memo":null}],"todo_progress":{"done":1,"total":2,"percent":50,"complete":false}}});
        let body = panel(json!({"id":5,"classification":"work","text":"보드","business_status":"in_progress",
            "business_status_label":"진행 중"}), Some(todos.clone()), 60, false);
        assert!(body.contains("진행 1/2"));
        assert!(body.contains("해야 할 일") && body.contains("☑ API — 끝") && body.contains("☐ TUI"));
        assert!(!body.contains("둘째 줄"));
        let closed = panel(json!({"id":5,"classification":"work","text":"보드","business_status":"done",
            "business_status_label":"완료","execution_status":"done"}), Some(todos), 60, false);
        assert!(closed.contains("닫히지 않은 할 일 1건") && !closed.contains("실행 기록 미종료"));
        let none = panel(json!({"id":6,"classification":"work","text":"할 일 없음","progress":{"numerator":1,"denominator":3}}), None, 60, false);
        assert!(none.contains("진행 1/3") && !none.contains("해야 할 일"));
    }

    #[test]
    fn detail_p2b_04_wrap_prefers_spaces_and_stays_lossless() {
        let text = "식별자 cd4de956-e54b-4c21 경로 /Users/eunsol/Project";
        for width in [6, 12, 20, 40] {
            let lines = wrap(text, width);
            assert_eq!(lines.concat(), text);
            assert!(lines.iter().all(|line| line.width() <= width));
        }
        assert!(wrap(text, 30).iter().any(|line| line.contains("cd4de956-e54b-4c21")));
    }

    #[test]
    fn list_keys_move_scroll_and_sync_at_both_boundaries() {
        let task = snapshot();
        let rows = roots(&task, 0);
        for (down, up) in [(KeyCode::Down, KeyCode::Up),
            (KeyCode::Char('j'), KeyCode::Char('k')),
            (KeyCode::Char('ㅓ'), KeyCode::Char('ㅏ')),
            (KeyCode::Char('\u{1165}'), KeyCode::Char('\u{1161}'))] {
            let mut bar = List::default();
            let mut popup = List::default();
            for (index, (code, expected, top)) in [
                (down, 7, 0), (down, 3, 0), (down, 2, 1), (down, 2, 1),
                (up, 3, 1), (up, 7, 0), (up, 7, 0),
            ].into_iter().enumerate() {
                let mut key = KeyEvent::new(code, KeyModifiers::NONE);
                if matches!(index, 2 | 3 | 5 | 6) { key.kind = KeyEventKind::Repeat; }
                let input = Event::Key(key);
                let BarInput::Move { up } = bar_input(&input) else { panic!("ignored {key:?}") };
                move_bar(&task, &mut bar, up, 5);
                let direction = list_key(&input).unwrap();
                assert_eq!(direction, if up { KeyCode::Up } else { KeyCode::Down });
                popup.move_selection(&rows, direction == KeyCode::Up, 2);
                assert_eq!((bar.selected, bar.top), (Some(expected), top));
                assert_eq!(List::decode(&popup.packet()), Some(bar.clone()));
                assert!(detail_lines(&task, popup.selected, 60, None)[0].starts_with(&format!("#{expected} ")));
            }
        }
    }

    #[test]
    fn list_keys_ignore_modifiers_releases_and_unrelated_text() {
        for modifiers in [KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::ALT] {
            assert_eq!(list_key(&Event::Key(KeyEvent::new(KeyCode::Char('j'), modifiers))), None);
        }
        let mut key = KeyEvent::new(KeyCode::Char('ㅏ'), KeyModifiers::NONE);
        key.kind = KeyEventKind::Release;
        assert_eq!(list_key(&Event::Key(key)), None);
        for ch in ['J', 'K', '어', '아', '가', 'ㄱ'] {
            assert!(matches!(bar_input(&Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))), BarInput::Ignore));
        }
        assert_eq!(list_key(&Event::Paste("jkㅓㅏ".into())), None);
    }

    #[test]
    fn refresh_requires_a_single_control_r_press_in_the_bar() {
        let mut key = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(matches!(bar_input(&Event::Key(key)), BarInput::Refresh));
        assert_eq!(list_key(&Event::Key(key)), None);
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            key.kind = kind;
            assert!(matches!(bar_input(&Event::Key(key)), BarInput::Ignore));
        }
        for modifiers in [KeyModifiers::NONE, KeyModifiers::ALT, KeyModifiers::CONTROL | KeyModifiers::SHIFT] {
            let event = Event::Key(KeyEvent::new(KeyCode::Char('r'), modifiers));
            assert!(matches!(bar_input(&event), BarInput::Ignore));
        }
    }

    #[test]
    fn bottom_mouse_ignores_action_and_only_enter_opens() {
        let event = |kind| Event::Mouse(MouseEvent { kind, row: 2, column: 8, modifiers: KeyModifiers::NONE });
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(matches!(bar_input(&event(MouseEventKind::Down(MouseButton::Left))), BarInput::Ignore));
        assert!(matches!(bar_input(&event(MouseEventKind::ScrollDown)), BarInput::Ignore));
        assert!(matches!(bar_input(&key(KeyCode::Down)), BarInput::Move { up:false }));
        assert!(matches!(bar_input(&key(KeyCode::Char('t'))), BarInput::Ignore));
        assert!(matches!(bar_input(&key(KeyCode::Enter)), BarInput::Open));
        let mut context = json!({"pane_id":"hud","workspace_id":"home","tab_id":"main","focused":true});
        let params = |s: &Value| popup_params("hud", s, Path::new("state"));
        let request = params(&context).unwrap();
        assert_eq!(request["placement"], "popup");
        assert!(request.get("target_pane_id").is_none() && request.get("workspace_id").is_none());
        context["pane_id"] = json!("other");
        assert!(params(&context).is_none());
        context["pane_id"] = json!("hud");
        context["agent"] = json!("codex");
        assert!(params(&context).is_none());
        context["agent"] = Value::Null;
        context["focused"] = json!(false);
        assert!(params(&context).is_none());
    }

    #[test]
    fn popup_waits_for_user_selection_after_accept() {
        let (server, client) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let popup = Popup::connected(server, "snapshot".into()).unwrap();
        let mut reader = BufReader::new(client);
        let mut packet = String::new();
        reader.read_line(&mut packet).unwrap();
        assert_eq!(packet, "snapshot\n");
        assert!(matches!(popup.selection.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)));
        writeln!(reader.get_mut(), "[7,1,0,0]").unwrap();
        let list = popup.selection.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!((list.selected, list.top), (Some(7), 1));
    }

    #[test]
    fn popup_left_hit_updates_selection_and_round_trips_view_state() {
        let task = popup_snapshot(&snapshot());
        let mut list = List { filter: 0, ..List::default() };
        let rows = roots(&task, list.filter);
        list.select(&rows, 0, 2);
        assert!(detail_lines(&task, list.selected, 60, None)[0].contains("업무 제목"));
        assert_eq!(popup_click(2, 39, 39, 2, 0), None);
        assert_eq!(popup_click(0, 3, 39, 2, 0), None);
        list.select(&rows, popup_click(2, 3, 39, 2, 0).unwrap(), 2);
        assert_eq!(list.selected, Some(3));
        let results = json!({"3":[{"summary":"개인 결과"}]});
        let right = detail_lines(&task, list.selected, 60, Some(&results));
        assert!(right[0].contains("개인 제목"));
        assert!(right.iter().any(|line| line.contains("개인 결과")));
        assert!(!right.iter().any(|line| line.contains("하위 작업")));
        list.move_selection(&rows, false, 2);
        assert_eq!(list.selected, Some(2));
        assert_eq!(list.top, 1);
        list.detail_top = 4;
        assert_eq!(List::decode(&list.packet()), Some(list));
    }

    #[test]
    fn returning_from_filtered_popup_preserves_order_and_handles_empty_class() {
        let mut task = snapshot();
        let mut list = List::default();
        move_bar(&task, &mut list, false, 6);
        assert_eq!(list.selected, Some(7));
        move_bar(&task, &mut list, false, 6);
        move_bar(&task, &mut list, true, 6);
        assert_eq!(list.selected, Some(7));
        list.next_filter(&task, 5);
        list.next_filter(&task, 5);
        let mut returned = List::decode(&list.packet()).unwrap();
        assert_eq!((returned.filter, returned.selected), (2, Some(3)));
        let mut lines = vec![Vec::new(); 4];
        render_bar(&mut lines, 60, &task, &returned).unwrap();
        assert!(String::from_utf8_lossy(&lines[1]).contains("개인 제목"));
        assert!(lines[2].is_empty());
        task["records"].as_array_mut().unwrap().remove(2);
        returned.reset_empty(&task);
        assert_eq!(returned, List::default());
        assert_eq!(roots(&task, 0).into_iter().filter_map(id).collect::<Vec<_>>(), [7, 2]);
    }
}
