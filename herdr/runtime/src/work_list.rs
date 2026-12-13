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

pub const POPUP_SOCKET: &str = "VIBE_HERDR_WORK_LIST_SOCKET";
const SNAPSHOT_LIMIT: u64 = 1_048_576;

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

fn roots(task: &Value, filter: usize) -> Vec<&Value> {
    if !ready(task) { return Vec::new(); }
    records(task).filter(|record| record["parent_queue_id"].is_null()
        && record["parent_link"]["parent_queue_id"].is_null()
        && record["source_parent_queue_id"].is_null()
        && record["source"]["kind"] != "subtask"
        && FILTERS[filter].1.is_none_or(|class| record["classification"] == class)).collect()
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
    else if task["state"] == "unconnected" { "작업 큐 연결 미확인" }
    else { "작업 큐 조회 실패" }
}

pub fn render_bar(output: &mut [Vec<u8>], width: u16, task: &Value, list: &List) -> Result<()> {
    let (width, height) = (usize::from(width), output.len().min(4));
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
    let top = list.visible_top(&rows, height.saturating_sub(1));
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
    list.move_selection(&rows, up, usize::from(height.saturating_sub(3).min(3)));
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
        let snapshot = rpc("session.snapshot", json!({}))?;
        let params = popup_params(pane, &snapshot["snapshot"], &path)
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
        // Only the worker waits for selection changes; Drop wakes it on scope loss.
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

fn popup_params(pane: &str, snapshot: &Value, path: &Path) -> Option<Value> {
    // Herdr popups target the active pane and reject explicit split/tab targets.
    let info = snapshot["panes"].as_array()?.iter().find(|p| p["pane_id"] == pane)?;
    if snapshot["focused_pane_id"] != pane || info["focused"] != true || !info["agent"].is_null()
        || info["workspace_id"].as_str()?.is_empty() || info["workspace_id"] != snapshot["focused_workspace_id"]
        || info["tab_id"].as_str()?.is_empty() || info["tab_id"] != snapshot["focused_tab_id"] {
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
        &record["business_current_stage"]["id"]
    } else {
        if execution["definition_id"] != name || execution["definition_version"] != version {
            return None;
        }
        &execution["current_stage"]
    };
    let mut ids = std::collections::HashSet::new();
    let mut tokens = Vec::new();
    let mut focus = None;
    for (index, stage) in stages.iter().enumerate() {
        let key = nonempty(&stage["id"])?;
        if !ids.insert(key) { return None; }
        let label = nonempty(&stage["label"]).unwrap_or(key);
        let active = current == key;
        if active { focus = Some(index); }
        let confirmed = if business {
            let mut matches = record["business_stage_statuses"].as_array().into_iter().flatten()
                .filter(|entry| entry["id"] == key);
            matches.next().is_some_and(|entry| entry["status"] == "completed"
                && entry["derived_from_current_position"] != true
                && (entry["definition_id"].is_null() || entry["definition_id"] == name)
                && (entry["definition_version"].is_null() || entry["definition_version"] == version))
                && matches.next().is_none()
        } else {
            execution["completed_stages"].as_array().is_some_and(|done| done.contains(&stage["id"]))
        };
        let mark = match (active, confirmed) {
            (true, true) => "▶✓", (true, false) => "▶", (false, true) => "✓", _ => "?",
        };
        tokens.push(format!("{mark} {}", plain(label, usize::MAX)));
    }
    let kind = if business { "업무" } else { "실행" };
    Some(json!({"name":format!("{kind} 정의  {name} v{version}"), "tokens":tokens, "focus":focus}))
}

fn flow_line(flow: &Value, width: usize) -> String {
    let Some(stages) = flow["tokens"].as_array().filter(|s| !s.is_empty()) else {
        return plain("단계 정의 미확인", width);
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
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let clean = plain(&paragraph.replace('\t', "    "), usize::MAX);
        let mut start = 0;
        let mut used = 0;
        for (index, ch) in clean.char_indices() {
            let size = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + size > width && index > start {
                lines.push(clean[start..index].to_owned());
                start = index;
                used = 0;
            }
            used += size;
        }
        lines.push(clean[start..].to_owned());
    }
    lines
}

fn child_lines(lines: &mut Vec<String>, children: &[&Value], width: usize) {
    let number = children.iter().map(|r| r["id"].to_string().len()+1).max().unwrap_or(0).max(4);
    let state = children.iter().map(|r| status(r).width()).max().unwrap_or(0).max(4);
    if children.len() < 2 || width < number + state + 14 {
        for item in children {
            lines.extend(wrap(&format!("#{} {} · {}", item["id"], caption(item), status(item)), width));
        }
        return;
    }
    let title = width - number - state - 6;
    let mut append = |id: &str, label: &str, text: &str| {
        for (i, fragment) in wrap(text, title).iter().enumerate() {
            let (id, label) = if i == 0 { (id, label) } else { ("", "") };
            lines.push(format!("{} │ {} │ {fragment}", cell(id, number), cell(label, state)));
        }
    };
    append("번호", "상태", "제목");
    for item in children { append(&format!("#{}", item["id"]), status(item), caption(item)); }
}

fn detail_lines(task: &Value, selected: Option<i64>, width: usize, results: Option<&Value>) -> Vec<String> {
    if selected.is_none() || width < 2 { return Vec::new(); }
    let Some(record) = records(task).find(|row| id(row) == selected) else { return Vec::new(); };
    let mut lines = wrap(&format!("#{} {}", record["id"], caption(record)), width);
    let execution = match nonempty(&record["execution_status"]) {
        Some("queued") => "대기", Some("running") => "실행 중", Some("done") => "완료",
        Some("failed") => "실패", Some("cancelled") => "취소", Some(s) => s, None => "미확인",
    };
    let state = format!("{} · 업무 상태 {} · 실행 상태 {execution}", class_name(record), status(record));
    lines.extend(wrap(&state, width).iter().map(|s| styled(s, state_color(record), "1")));
    if let Some(name) = nonempty(&record["flow"]["name"]) { lines.extend(wrap(name, width)); }
    for (key, label) in [("phase","실행 단계"), ("received_at","접수"), ("updated_at","수정")] {
        if let Some(text) = nonempty(&record[key]) { lines.extend(wrap(&format!("{label}  {text}"), width)); }
    }
    if let Some(source) = nonempty(&record["source"]["key"]).or_else(|| nonempty(&record["source"]["identifier"])) {
        lines.extend(wrap(&format!("연관  {source}"), width));
    }
    let report = &record["user_report"];
    let result = results.and_then(|items| nonempty(&items[record["id"].to_string()][0]["summary"]));
    let mut seen = std::collections::HashSet::from([caption(record).trim().to_owned()]);
    let mut section = |label: &str, value: Option<&str>| {
        if let Some(text) = value.filter(|text| seen.insert(text.trim().to_owned())) {
            lines.push("─".repeat(width));
            lines.extend(wrap(label, width).iter().map(|s| styled(s, "1;36", "1")));
            lines.extend(wrap(text, width));
        }
    };
    section("목표", nonempty(&record["goal"]));
    section("완료 조건", nonempty(&record["completion_criteria"]));
    section("상세", nonempty(&report["current_description"]));
    section("진행", nonempty(&report["user_reported_current_progress"]));
    section("단계 근거", nonempty(&record["reason"]));
    section("결과", result);
    section("기록 결과", nonempty(&record["result"]));
    section("다음 행동", nonempty(&report["next_action"]));
    let children = records(task).filter(|row| {
        row["parent_queue_id"].as_i64().or_else(|| row["parent_link"]["parent_queue_id"].as_i64())
            .or_else(|| row["source_parent_queue_id"].as_i64()) == selected
    }).collect::<Vec<_>>();
    if !children.is_empty() {
        lines.push("─".repeat(width));
        lines.extend(wrap("하위 작업", width));
        child_lines(&mut lines, &children, width);
    }
    lines
}

fn popup_snapshot(task: &Value) -> Value {
    let rows = records(task).map(|record| json!({
        "id": record["id"], "classification": record["classification"], "text": record["text"],
        "business_status": record["business_status"], "business_status_label": record["business_status_label"],
        "flow": workflow(record), "reason":record["business_current_stage"]["reason"].as_str(),
        "execution_status":record["execution_status"], "phase":record["phase"],
        "received_at":record["received_at"], "updated_at":record["updated_at"],
        "parent_queue_id": record["parent_queue_id"],
        "source_parent_queue_id": record["source_parent_queue_id"],
        "parent_link": {"parent_queue_id": record["parent_link"]["parent_queue_id"]},
        "source": {"kind": record["source"]["kind"], "key":record["source"]["key"],
            "identifier":record["source"]["identifier"]},
        "goal": record["goal"].as_str(), "completion_criteria":record["completion_criteria"].as_str(),
        "result":record["result"].as_str(),
        "user_report": {
            "current_description": record["user_report"]["current_description"],
            "user_reported_current_progress":record["user_report"]["user_reported_current_progress"],
            "next_action": record["user_report"]["next_action"],
        },
    })).collect::<Vec<_>>();
    json!({"state":task["state"], "queue_api":task["queue_api"], "records":rows})
}

fn lookup_results(task: &Value) -> Receiver<Option<Value>> {
    let ids = roots(task, 0).into_iter().filter_map(id).map(|id| id.to_string()).collect::<Vec<_>>();
    let cli = task["queue_api"]["source_cli"].as_str().filter(|path| Path::new(path).is_absolute())
        .map(str::to_owned);
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut args = vec!["results", "by-task"];
        args.extend(ids.iter().map(String::as_str));
        let value = cli.filter(|_| !ids.is_empty()).and_then(|cli| {
            let raw = super::run(&cli, &args, Duration::from_secs(2)).ok()?;
            let packet = serde_json::from_str::<Value>(&raw).ok()?;
            packet["result"]["items"].as_object()?;
            Some(packet["result"]["items"].clone())
        });
        let _ = sender.send(value);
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
    // EOF revokes the frozen snapshot when the originating HUD loses scope or exits.
    let mut peer = stream.try_clone()?;
    let (sender, alive) = mpsc::channel::<()>();
    thread::spawn(move || { let _ = peer.read(&mut [0]); drop(sender); });
    let _screen = super::Screen::open()?;
    let lookup = lookup_results(task);
    let mut results = None;
    let mut lookup_failed = false;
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
        let mut details = detail_lines(task, list.selected, right, results.as_ref());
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
            lines[rows - 1] = plain(&format!("{} · ▶ 선택 · f 분류 · ↓ j/ㅓ · ↑ k/ㅏ · ←→ 상세 스크롤 · Esc 닫기", FILTERS[list.filter].0), columns).into_bytes();
        }
        frame.paint(&mut output, width, lines)?;
        let mut received = false;
        while !event::poll(Duration::from_millis(200))? {
            if let Err(TryRecvError::Disconnected) = alive.try_recv() { return Ok(()); }
            if let Ok(items) = lookup.try_recv() {
                lookup_failed = items.is_none();
                results = items;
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
                {"id":9,"text":"원천 하위","source":{"kind":"subtask"}},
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
        assert!(body.contains("업무 상태 진행 중 · 실행 상태 대기"));
        assert!(body.contains("custom v17"));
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
        let mut context = json!({"focused_pane_id":"hud","focused_workspace_id":"home","focused_tab_id":"main",
            "panes":[{"pane_id":"hud","workspace_id":"home","tab_id":"main","focused":true}]});
        let params = |s: &Value| popup_params("hud", s, Path::new("state"));
        let request = params(&context).unwrap();
        assert_eq!(request["placement"], "popup");
        assert!(request.get("target_pane_id").is_none() && request.get("workspace_id").is_none());
        context["focused_pane_id"] = json!("other");
        assert!(params(&context).is_none());
        context["focused_pane_id"] = json!("hud");
        context["panes"][0]["agent"] = json!("codex");
        assert!(params(&context).is_none());
        context["panes"][0]["agent"] = Value::Null;
        context["panes"][0]["focused"] = json!(false);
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
