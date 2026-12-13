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
            format!("{filter} · ↑↓ 선택 · Enter 상세")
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

fn row(width: usize, marker: &str, columns: [&str; 4]) -> String {
    // In narrow panes, spend remaining width on the title and keep the four columns in order.
    let lengths = [6, 6, 0, 9];
    let separators = if width >= 28 { " | " } else { "|" };
    let mut remaining = width.saturating_sub(2 + 3 * separators.len());
    let mut widths = [0; 4];
    for (index, minimum) in [(0, 2), (1, 2), (2, 2), (3, 2)] {
        widths[index] = minimum.min(remaining);
        remaining -= widths[index];
    }
    for index in [0, 1, 3] {
        let addition = (lengths[index] - widths[index]).min(remaining / 2);
        widths[index] += addition;
        remaining -= addition;
    }
    widths[2] += remaining;
    let cells = columns.iter().zip(widths).map(|(text, width)| cell(text, width)).collect::<Vec<_>>();
    plain(&format!("{marker} {}", cells.join(separators)), width)
}

fn list_row(record: &Value, width: usize, selected: bool) -> String {
    let class = match record["classification"].as_str() {
        Some("work") => "업무",
        Some("personal") => "개인",
        _ => "미분류",
    };
    row(width, if selected { "▶" } else { " " },
        [class, &format!("#{}", record["id"]), caption(record), status(record)])
}

fn list_heading(width: usize) -> String { row(width, " ", ["분류", "번호", "제목", "상태"]) }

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

pub enum BarInput { Ignore, Move { up: bool }, Open, Exit, ResetEmpty }

pub fn bar_input(event: &Event) -> BarInput {
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => match key.code {
            KeyCode::Up => BarInput::Move { up: true },
            KeyCode::Down => BarInput::Move { up: false },
            KeyCode::Enter => BarInput::Open,
            KeyCode::Char('f') => BarInput::ResetEmpty,
            KeyCode::Char('q') | KeyCode::Esc => BarInput::Exit,
            _ => BarInput::Ignore,
        },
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
    Some(json!({
        "plugin_id":"vibe.top-alert", "entrypoint":"tui", "placement":"popup", "focus":true,
        "width":"100%", "height":"90%", "env":{(POPUP_SOCKET):path}
    }))
}

fn popup_click(row: u16, column: u16, split: usize, body: usize, top: usize) -> Option<usize> {
    (usize::from(column) < split && row > 0 && usize::from(row) <= body)
        .then(|| top + usize::from(row) - 1)
}

fn detail(task: &Value, selected: Option<i64>, results: Option<&Value>) -> Vec<String> {
    if selected.is_none() { return Vec::new(); }
    let Some(record) = records(task).find(|row| id(row) == selected) else { return Vec::new(); };
    let description = record["user_report"]["current_description"].as_str()
        .or_else(|| record["goal"].as_str()).unwrap_or("미기록");
    let handoff = record["user_report"]["next_action"].as_str().unwrap_or("미기록");
    let result = results.and_then(|items| {
        items[record["id"].to_string()][0]["summary"].as_str()
    }).or_else(|| record["result"].as_str())
        .unwrap_or(if results.is_some() { "미기록" } else { "조회 미확인" });
    let source = record["source"]["key"].as_str()
        .or_else(|| record["source"]["identifier"].as_str()).unwrap_or("미기록");
    let children = records(task).filter(|row| row["parent_queue_id"].as_i64() == selected)
        .map(|row| format!("#{} {} · {}", row["id"], caption(row), status(row))).collect::<Vec<_>>();
    let mut lines = vec![format!("#{} {} · {}", record["id"], caption(record), status(record)),
        format!("상세  {description}")];
    if let Some(stage) = record["business_current_stage"]["label"].as_str() {
        lines.push(format!("단계  {stage}"));
    }
    lines.extend([
        format!("하위  {}", if children.is_empty() { "조회 목록에 없음".to_owned() } else { children.join("\n      ") }),
        format!("결과  {result}"), format!("인계  {handoff}"), format!("연관  {source}")
    ]);
    lines
}

fn popup_snapshot(task: &Value) -> Value {
    let rows = records(task).map(|record| json!({
        "id": record["id"], "classification": record["classification"], "text": record["text"],
        "business_status_label": record["business_status_label"],
        "business_current_stage": {"label": record["business_current_stage"]["label"]},
        "parent_queue_id": record["parent_queue_id"],
        "source_parent_queue_id": record["source_parent_queue_id"],
        "parent_link": {"parent_queue_id": record["parent_link"]["parent_queue_id"]},
        "source": {"kind": record["source"]["kind"], "key":record["source"]["key"],
            "identifier":record["source"]["identifier"]},
        "goal": record["goal"], "result":record["result"].as_str(),
        "user_report": {
            "current_description": record["user_report"]["current_description"],
            "next_action": record["user_report"]["next_action"],
        },
    })).collect::<Vec<_>>();
    json!({"state":task["state"], "queue_api":task["queue_api"], "records":rows})
}

fn detail_lines(task: &Value, selected: Option<i64>, width: usize, results: Option<&Value>) -> Vec<String> {
    let mut result = Vec::new();
    for line in detail(task, selected, results) {
        for paragraph in line.lines() {
            let mut rest = paragraph;
            while !rest.is_empty() {
                let mut used = 0;
                let end = rest.char_indices().find_map(|(index, letter)| {
                    used += unicode_width::UnicodeWidthChar::width(letter).unwrap_or(0);
                    (used > width).then_some(index)
                }).unwrap_or(rest.len());
                if end == 0 { break; }
                result.push(plain(&rest[..end], width));
                rest = &rest[end..];
            }
        }
    }
    result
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
    let mut output = io::stdout();
    let mut frame = ViewFrame::default();
    loop {
        if let Err(TryRecvError::Disconnected) = alive.try_recv() { break; }
        let (width, height) = terminal::size()?;
        let (columns, rows) = (usize::from(width), usize::from(height));
        let split = if columns >= 40 { columns * 2 / 5 } else { columns / 2 };
        let body = rows.saturating_sub(2);
        let items = roots(task, list.filter);
        let top = list.visible_top(&items, body);
        let details = detail_lines(task, list.selected, columns.saturating_sub(split + 1), results.as_ref());
        list.detail_top = list.detail_top.min(details.len().saturating_sub(body));
        let mut lines = vec![Vec::new(); rows];
        if rows > 0 {
            lines[0] = list_heading(split).into_bytes();
            if split < columns {
                queue!(lines[0], cursor::MoveToColumn(split as u16))?;
                write!(lines[0], "{}", plain("│ 상세", columns - split))?;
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
            lines[rows - 1] = plain(&format!("{} · f 분류 · ↑↓ 선택 · ←→ 상세 스크롤 · Esc 닫기", FILTERS[list.filter].0), columns).into_bytes();
        }
        frame.paint(&mut output, width, lines)?;
        let mut received = false;
        while !event::poll(Duration::from_millis(200))? {
            if let Err(TryRecvError::Disconnected) = alive.try_recv() { return Ok(()); }
            if let Ok(items) = lookup.try_recv() {
                results = items;
                received = true;
                break;
            }
        }
        if received { continue; }
        let before = list.clone();
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => break,
                KeyCode::Up | KeyCode::Down => list.move_selection(&items, key.code == KeyCode::Up, body),
                KeyCode::Left => list.detail_top = list.detail_top.saturating_sub(1),
                KeyCode::Right => list.detail_top = (list.detail_top + 1).min(details.len().saturating_sub(body)),
                KeyCode::Char('f') => list.next_filter(task, body),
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
        assert!(detail(&task, Some(7), None).iter().any(|line| line.contains("#8 하위 작업")));
        assert!(!detail(&task, Some(3), None).iter().any(|line| line.contains("#8")));
    }

    #[test]
    fn narrow_rows_and_empty_vs_failed() {
        let task = snapshot();
        let mut empty = task.clone();
        empty["records"] = json!([]);
        assert_eq!(empty_message(&empty), "표시할 최상위 작업 없음");
        empty["queue_api"]["api_ready"] = json!(false);
        assert_eq!(empty_message(&empty), "작업 큐 조회 실패");
        for width in [1, 8, 24, 38, 84] {
            let mut rows = vec![Vec::new(); 4];
            render_bar(&mut rows, width, &task, &List::default()).unwrap();
            assert!(rows.iter().all(|row| String::from_utf8_lossy(row).width() <= usize::from(width)));
        }
        assert!(list_heading(84).contains("분류   | 번호   | 제목"));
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
        assert!(detail(&task, list.selected, None)[0].contains("업무 제목"));
        assert_eq!(popup_click(2, 39, 39, 2, 0), None);
        assert_eq!(popup_click(0, 3, 39, 2, 0), None);
        list.select(&rows, popup_click(2, 3, 39, 2, 0).unwrap(), 2);
        assert_eq!(list.selected, Some(3));
        let results = json!({"3":[{"summary":"개인 결과"}]});
        let right = detail(&task, list.selected, Some(&results));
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
