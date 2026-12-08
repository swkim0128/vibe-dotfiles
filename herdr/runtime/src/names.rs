//! 탭·패널 이름 일치와 스레드 ↔ 실행 탭 대응 점검 (T1~T3).
//! 조회 전용이다. Herdr 공식 tab/pane 목록과 `vibe terminal exec-tabs` JSON만 읽고
//! 이름·탭·셸 설정은 바꾸지 않는다. 권장 조치는 사용자가 실행할 명령으로만 보여 준다.
use super::{plain, quick, rpc_timeout, run, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

pub const MODEL: &str = "모델명 잔존";
pub const SHELL: &str = "셸 제목 원복";
pub const FORMAT: &str = "라벨 형식 위반";
pub const DIFFERENT: &str = "탭·패널 이름 다름";
const REASONS: [&str; 4] = [MODEL, SHELL, FORMAT, DIFFERENT];

fn prefixes(config: &Value) -> Vec<String> {
    let configured = config["tab_prefixes"].as_array().map(|items| items.iter().filter_map(Value::as_str)
        .filter(|prefix| !prefix.is_empty()).map(str::to_owned).collect::<Vec<_>>()).unwrap_or_default();
    if configured.is_empty() { vec!["작업 · ".into(), "exec · ".into()] } else { configured }
}

fn exec_prefix(config: &Value) -> String {
    config["exec_prefix"].as_str().filter(|prefix| !prefix.is_empty()).unwrap_or("exec · ").to_owned()
}

fn interval(config: &Value) -> Duration {
    Duration::from_secs(config["interval_seconds"].as_u64().filter(|seconds| (5..=3600).contains(seconds)).unwrap_or(30))
}

fn patterns(config: &Value) -> Vec<Regex> {
    config["model_patterns"].as_array().into_iter().flatten().filter_map(Value::as_str)
        .filter_map(|pattern| Regex::new(pattern).ok()).collect()
}

/// view.json `names`는 선택 항목이다. 있으면 형식만 확인한다.
pub fn validate(config: &Value) -> Result<()> {
    if config.is_null() { return Ok(()); }
    if !config.is_object() { return Err("view.json: names는 객체여야 합니다".into()); }
    if !config["interval_seconds"].is_null() && !config["interval_seconds"].as_u64().is_some_and(|s| (5..=3600).contains(&s)) {
        return Err("view.json: names.interval_seconds 범위 5..3600".into());
    }
    for key in ["model_patterns", "tab_prefixes"] {
        if !config[key].is_null() && !config[key].as_array().is_some_and(|items| items.iter().all(|item| item.as_str().is_some_and(|v| !v.is_empty()))) {
            return Err(format!("view.json: names.{key}는 비어 있지 않은 문자열 배열이어야 합니다").into());
        }
    }
    for pattern in config["model_patterns"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        Regex::new(pattern).map_err(|error| format!("view.json: names.model_patterns {pattern}: {error}"))?;
    }
    if let Some(color) = config.get("color").filter(|value| !value.is_null()) {
        let color = color.as_str().ok_or("view.json: names.color는 SGR 문자열이어야 합니다")?;
        if color.is_empty() || !color.split(';').all(|part| part.parse::<u8>().is_ok_and(|code| code <= 107)) {
            return Err("view.json: names.color는 0..107 SGR 코드만 지원합니다".into());
        }
    }
    Ok(())
}

/// 공식 `terminal_title_stripped`가 남긴 앞쪽 진행 표시(점자 스피너·별표 등)만 걷어 낸다.
pub fn clean_title(value: &str) -> String {
    value.trim_start_matches(|c: char| c.is_whitespace() || ('\u{2800}'..='\u{28ff}').contains(&c)
        || "✳✶✻✽✢✦*●○◐◓◑◒".contains(c)).trim().to_owned()
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn exec_tabs(config: &Value) -> Value {
    let timeout = Duration::from_secs(config["exec_timeout_seconds"].as_u64().filter(|s| (1..=10).contains(s)).unwrap_or(4));
    let defaults = json!([["vibe", "terminal", "exec-tabs"], ["vibe-terminal", "exec-tabs"]]);
    let commands = config["exec_commands"].as_array().filter(|items| !items.is_empty())
        .unwrap_or_else(|| defaults.as_array().unwrap());
    let mut error = "명령 없음".to_owned();
    for command in commands {
        let argv = command.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
        let Some((program, args)) = argv.split_first() else { continue; };
        match run(program, args, timeout) {
            Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(data) if ["threads", "orphans", "unmapped"].iter().all(|key| data[key].is_array()) =>
                    return json!({"state":"observed","data":data,"command":argv}),
                _ => error = format!("{}: JSON 형식 불일치", argv.join(" ")),
            },
            Err(failure) => error = format!("{}: {failure}", argv.join(" ")),
        }
    }
    json!({"state":"failed","error":error})
}

/// 수집 루프의 백그라운드 스레드에서 한 번 실행한다. 실패는 항목별로 남긴다.
pub fn collect(config: &Value, own_pane: Option<&str>, parent_pane: Option<&str>) -> Value {
    let timeout = Duration::from_millis(config["rpc_timeout_ms"].as_u64().filter(|ms| (100..=5000).contains(ms)).unwrap_or(800));
    let tabs = rpc_timeout("tab.list", json!({}), timeout).ok().and_then(|value| value["tabs"].as_array().cloned());
    let panes = rpc_timeout("pane.list", json!({}), timeout).ok().and_then(|value| value["panes"].as_array().cloned());
    let exec = exec_tabs(config);
    let current_tab = panes.as_ref().and_then(|panes| [parent_pane, own_pane].into_iter().flatten()
        .find_map(|id| panes.iter().find(|pane| pane["pane_id"] == id)?["tab_id"].as_str().map(str::to_owned)));
    let mut running = Value::Null;
    if let (Some(panes), Some(tab)) = (&panes, &current_tab) {
        let row = exec["data"]["threads"].as_array().and_then(|rows| rows.iter()
            .find(|row| row["thread_tab_id"] == tab.as_str() && row["status"] == "ok"));
        if let Some(row) = row {
            let (mut busy, mut unknown) = (false, false);
            for pane in panes.iter().filter(|pane| pane["tab_id"] == row["exec_tab_id"]) {
                match rpc_timeout("pane.process_info", json!({"pane_id":pane["pane_id"]}), timeout) {
                    Ok(info) => match info["process_info"]["foreground_processes"].as_array() {
                        Some(processes) => busy |= processes.iter().any(|process| process["pid"] != info["process_info"]["shell_pid"]),
                        None => unknown = true,
                    },
                    Err(_) => unknown = true,
                }
            }
            running = if busy { json!(true) } else if unknown { Value::Null } else { json!(false) };
        }
    }
    json!({"tabs":tabs,"panes":panes,"exec":exec,"own_pane":own_pane,"current_tab":current_tab,
        "current_running":running,"observed_at":quick("date", &["+%H:%M:%S"]).unwrap_or_default()})
}

fn mismatch(tab: &Value, pane: Option<&Value>, reason: &str, label: Option<&str>, title: Option<&str>, expected: &str, actions: Vec<String>) -> Value {
    json!({"workspace_id":tab["workspace_id"],"tab_id":tab["tab_id"],"tab_label":tab["label"],
        "pane_id":pane.map(|pane| pane["pane_id"].clone()),"agent":pane.map(|pane| pane["agent"].clone()),
        "reason":reason,"label":label,"title":title,"expected":expected,"actions":actions})
}

/// 수집 스냅샷을 이상 항목으로 바꾼다. 순수 함수라 fixture로 검증한다.
pub fn analyze(snapshot: &Value, config: &Value) -> Value {
    let prefixes = prefixes(config);
    let exec_prefix = exec_prefix(config);
    let patterns = patterns(config);
    let model = |value: &str| patterns.iter().any(|pattern| pattern.is_match(value));
    let rows = snapshot["exec"]["data"]["threads"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    // 실행 탭의 상주 패널은 상주 이름을 label로 쓰므로 비교에서 뺀다(매핑 JSON 그대로).
    let residents = rows.iter().flat_map(|row| row["resident"].as_object().into_iter().flatten())
        .filter_map(|(_, entry)| entry["terminal_id"].as_str()).collect::<HashSet<_>>();
    let mut items = Vec::new();
    let names_state = if snapshot["tabs"].is_array() && snapshot["panes"].is_array() { "observed" } else { "failed" };
    let panes = snapshot["panes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for tab in snapshot["tabs"].as_array().into_iter().flatten() {
        let label = tab["label"].as_str().unwrap_or("").trim();
        // 이름 없이 접두만 남은 탭(`작업 ·`)도 형식 위반으로 잡는다.
        let Some(prefix) = prefixes.iter().find(|prefix| label.starts_with(prefix.as_str()) || label == prefix.trim_end()) else { continue; };
        let is_exec = *prefix == exec_prefix;
        if label.get(prefix.len()..).is_none_or(|rest| rest.trim().is_empty()) || model(label) {
            let expected = format!("{prefix}<스레드 이름>");
            let action = format!("herdr tab rename {} {}", tab["tab_id"].as_str().unwrap_or("?"), quote(&expected));
            items.push(mismatch(tab, None, if model(label) { MODEL } else { FORMAT }, Some(label), None, &expected, vec![action]));
            continue;
        }
        for pane in panes.iter().filter(|pane| pane["tab_id"] == tab["tab_id"]) {
            if pane["pane_id"].as_str().is_some_and(|id| Some(id) == snapshot["own_pane"].as_str()) { continue; }
            if is_exec && pane["terminal_id"].as_str().is_some_and(|id| residents.contains(id)) { continue; }
            let pane_label = pane["label"].as_str().map(str::trim).filter(|value| !value.is_empty());
            let title = pane["terminal_title_stripped"].as_str().filter(|value| !value.trim().is_empty())
                .or_else(|| pane["terminal_title"].as_str()).map(clean_title).filter(|value| !value.is_empty());
            let label_ok = pane_label == Some(label);
            let title_ok = title.as_deref().is_none_or(|title| title == label);
            if label_ok && title_ok { continue; }
            let agent = pane["agent"].as_str().map(str::trim).filter(|value| !value.is_empty());
            let wrong = [(!label_ok).then_some(pane_label).flatten(), (!title_ok).then_some(title.as_deref()).flatten()];
            let label_format_bad = !label_ok && pane_label.is_none_or(|value| prefixes.iter()
                .find(|prefix| value.starts_with(prefix.as_str()))
                .is_none_or(|kind| (*kind == exec_prefix) != is_exec || value[kind.len()..].trim().is_empty()));
            let reason = if wrong.iter().flatten().any(|value| model(value)) { MODEL }
                else if label_format_bad { FORMAT }
                else if label_ok && agent.is_none() { SHELL }
                else { DIFFERENT };
            let mut actions = Vec::new();
            if !label_ok {
                actions.push(format!("herdr pane rename {} {}", pane["pane_id"].as_str().unwrap_or("?"), quote(label)));
            }
            if !title_ok {
                actions.push(match agent {
                    Some("claude") => format!("Claude 대화에서 /rename {label}"),
                    None => format!("셸에서 DISABLE_AUTO_TITLE=true 후 제목을 {} 로 설정 · dotfiles zsh가 적용된 셸은 재시작하면 자동 고정", quote(label)),
                    Some(agent) => format!("{agent} 대화의 제목을 {} 로 변경", quote(label)),
                });
            }
            items.push(mismatch(tab, Some(pane), reason, pane_label, title.as_deref(), label, actions));
        }
    }
    let exec = &snapshot["exec"];
    let exec_report = if exec["state"] == "observed" {
        let data = &exec["data"];
        let split = Regex::new(r"^(.*\S) ·(\d+)$").unwrap();
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        let live = rows.iter().filter(|row| matches!(row["status"].as_str(), Some("ok" | "orphan")))
            .filter_map(|row| row["exec_label"].as_str())
            .chain(data["unmapped"].as_array().into_iter().flatten().filter_map(|tab| tab["label"].as_str()));
        for label in live.filter(|label| label.starts_with(exec_prefix.as_str())) {
            let base = split.captures(label).map(|capture| capture[1].to_owned()).unwrap_or_else(|| label.to_owned());
            groups.entry(base).or_default().push(label.to_owned());
        }
        let splits = groups.into_iter().filter(|(_, labels)| labels.len() > 1)
            .map(|(base, labels)| json!({"base":base,"labels":labels})).collect::<Vec<_>>();
        let current = snapshot["current_tab"].as_str().and_then(|tab| {
            let matching = rows.iter().filter(|row| row["thread_tab_id"] == tab).collect::<Vec<_>>();
            matching.iter().find(|row| row["status"] == "ok").or(matching.first()).map(|row| (*row).clone())
        });
        json!({"state":"observed","splits":splits,
            "cleanup":data["orphans"].as_array().map_or(0, Vec::len) + data["unmapped"].as_array().map_or(0, Vec::len),
            "orphans":data["orphans"],"unmapped":data["unmapped"],"current":current,
            "current_tab":snapshot["current_tab"],"current_running":snapshot["current_running"]})
    } else {
        json!({"state":"failed","error":exec["error"]})
    };
    json!({"state":"observed","names_state":names_state,"mismatches":items,"exec":exec_report,
        "observed_at":snapshot["observed_at"]})
}

/// 이상이 있을 때만 알림 행 왼쪽에 붙일 요약. 정상이면 빈 문자열이다.
pub fn summary(report: &Value) -> String {
    if report["state"] != "observed" { return String::new(); }
    let mut parts = Vec::new();
    if report["names_state"] != "observed" { parts.push("이름 조회 실패".to_owned()); }
    else if let Some(count) = report["mismatches"].as_array().map(Vec::len).filter(|count| *count > 0) {
        parts.push(format!("이름 불일치 {count}"));
    }
    let exec = &report["exec"];
    if exec["state"] != "observed" { parts.push("exec 조회 실패".into()); } else {
        if let Some(count) = exec["splits"].as_array().map(Vec::len).filter(|count| *count > 0) { parts.push(format!("exec 분할 {count}")); }
        if let Some(count) = exec["cleanup"].as_u64().filter(|count| *count > 0) { parts.push(format!("exec 정리 대상 {count}")); }
    }
    parts.join(" · ")
}

fn shown(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| "—".into())
}

pub fn detail_lines(report: &Value, refreshing: bool) -> Vec<String> {
    if report["state"] != "observed" {
        return vec!["탭·패널 이름 점검 · 조회 중".into()];
    }
    let mut lines = vec![format!("탭·패널 이름 점검 · 조회 {}{} · 모든 workspace의 작업·exec 탭 · 조회 전용(이름·탭 변경 없음)",
        shown(&report["observed_at"]), if refreshing { " · 갱신 중" } else { "" })];
    let items = report["mismatches"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if report["names_state"] != "observed" {
        lines.push("이름 조회 실패 · Herdr tab/pane 목록을 읽지 못함".into());
    } else if items.is_empty() {
        lines.push("이름 불일치 없음".into());
    } else {
        let counts = REASONS.iter().filter_map(|reason| {
            let count = items.iter().filter(|item| item["reason"] == *reason).count();
            (count > 0).then(|| format!("{reason} {count}"))
        }).collect::<Vec<_>>().join(" · ");
        lines.push(format!("이름 불일치 {} · {counts}", items.len()));
        for item in items {
            let pane = match item["pane_id"].as_str() {
                Some(id) => format!("패널 {id} ({})", item["agent"].as_str().filter(|agent| !agent.is_empty()).unwrap_or("셸")),
                None => "탭 이름".into(),
            };
            lines.push(format!("- [{}] 탭 {} ({}) · {pane}", shown(&item["reason"]), shown(&item["tab_label"]), shown(&item["tab_id"])));
            lines.push(format!("  현재 label {} · 제목 {} · 기대 {}", shown(&item["label"]), shown(&item["title"]), shown(&item["expected"])));
            for action in item["actions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                lines.push(format!("  권장: {action}"));
            }
        }
    }
    let exec = &report["exec"];
    if exec["state"] != "observed" {
        lines.push(format!("exec 조회 실패 · {}", shown(&exec["error"])));
        return lines;
    }
    let splits = exec["splits"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if splits.is_empty() { lines.push("exec 분할 없음".into()); }
    for split in splits {
        let labels = split["labels"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        lines.push(format!("exec 분할: {labels} · 닫기·병합은 원인 확인 후 사용자 확인으로만"));
    }
    let cleanup = exec["cleanup"].as_u64().unwrap_or(0);
    if cleanup == 0 { lines.push("exec 정리 대상 없음".into()); } else {
        let orphans = exec["orphans"].as_array().into_iter().flatten()
            .map(|row| format!("고아 {}", shown(&row["exec_label"]))).collect::<Vec<_>>();
        let unmapped = exec["unmapped"].as_array().into_iter().flatten()
            .map(|tab| format!("미매핑 {}", shown(&tab["label"]))).collect::<Vec<_>>();
        lines.push(format!("exec 정리 대상 {cleanup}: {} · 닫기는 사용자 확인 후", [orphans, unmapped].concat().join(", ")));
    }
    match exec["current"].as_object() {
        Some(row) => {
            let residents = row.get("resident").and_then(Value::as_object);
            let total = residents.map_or(0, |items| items.len());
            let alive = residents.map_or(0, |items| items.values().filter(|entry| entry["alive"] == true).count());
            let running = match exec["current_running"].as_bool() { Some(true) => "실행 중", Some(false) => "유휴", None => "미확인" };
            lines.push(format!("현재 스레드 {} → 실행 탭 {} ({}) · 상주 패널 {alive}/{total} · {running}",
                shown(&row["thread_label"]), shown(&row["exec_label"]), shown(&row["status"])));
        }
        None => lines.push(format!("현재 스레드({}) 실행 탭 없음", shown(&exec["current_tab"]))),
    }
    lines
}

pub fn overlay(output: &mut [Vec<u8>], width: u16, height: u16, report: &Value, offset: &mut usize, refreshing: bool) -> Result<()> {
    let columns = usize::from(width).max(1);
    let mut wrapped = Vec::new();
    for line in detail_lines(report, refreshing) {
        let mut row = String::new();
        let mut used = 0;
        for c in line.chars().filter(|c| !c.is_control()) {
            let size = c.width().unwrap_or(0);
            if used + size > columns && !row.is_empty() { wrapped.push(row); row = String::new(); used = 0; }
            row.push(c); used += size;
        }
        wrapped.push(row);
    }
    let visible = usize::from(height.saturating_sub(1));
    *offset = (*offset).min(wrapped.len().saturating_sub(visible));
    for (index, line) in wrapped.iter().skip(*offset).take(visible).enumerate() {
        write!(output[index], "{}", plain(line, columns))?;
    }
    if height > 0 {
        write!(output[usize::from(height - 1)], "{}", plain("이름 점검 상세 · ↑↓/jk/ㅓㅏ 스크롤 · n/Esc 복귀 · 조회 전용", columns))?;
    }
    Ok(())
}

/// 기존 화면 루프 안에서 정해진 간격으로 한 번씩만 수집한다. 별도 프로세스·폴러를 두지 않는다.
pub struct NameRefresh {
    pending: Option<Receiver<Value>>,
    next: Instant,
    again: bool,
    collector: fn(&Value, Option<&str>, Option<&str>) -> Value,
    pub report: Value,
}

impl NameRefresh {
    pub fn new() -> Self {
        Self { pending: None, next: Instant::now(), again: false, collector: collect, report: json!({"state":"pending"}) }
    }

    /// 상세를 열 때 최신값을 즉시 한 번 더 읽는다.
    pub fn force(&mut self) {
        if self.pending.is_some() { self.again = true; } else { self.next = Instant::now(); }
    }

    pub fn refreshing(&self) -> bool { self.pending.is_some() }

    pub fn poll(&mut self, config: &Value, own_pane: Option<&str>, parent_pane: Option<&str>) -> bool {
        let mut changed = false;
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(snapshot) => {
                    self.pending = None;
                    self.report = analyze(&snapshot, config);
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.report = json!({"state":"observed","names_state":"failed","mismatches":[],
                        "exec":{"state":"failed","error":"수집 중단"}});
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
            if self.pending.is_none() && self.again { self.again = false; self.next = Instant::now(); }
        }
        if self.pending.is_none() && Instant::now() >= self.next {
            let (send, receive) = mpsc::channel();
            let config = config.clone();
            let own = own_pane.map(str::to_owned);
            let parent = parent_pane.map(str::to_owned);
            let collector = self.collector;
            self.pending = Some(receive);
            self.next = Instant::now() + interval(&config);
            thread::spawn(move || { let _ = send.send(collector(&config, own.as_deref(), parent.as_deref())); });
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Value { crate::test_view()["names"].clone() }

    fn tab(id: &str, label: &str) -> Value { json!({"tab_id":id,"workspace_id":id.split(':').next().unwrap(),"label":label}) }

    fn pane(id: &str, tab: &str, label: Option<&str>, title: Option<&str>, agent: Option<&str>) -> Value {
        json!({"pane_id":id,"tab_id":tab,"terminal_id":format!("term-{id}"),"label":label,
            "terminal_title_stripped":title,"agent":agent})
    }

    fn exec(threads: Value, orphans: Value, unmapped: Value) -> Value {
        json!({"state":"observed","data":{"workspace_id":"wX","threads":threads,"orphans":orphans,"unmapped":unmapped}})
    }

    fn snapshot(tabs: Value, panes: Value, exec: Value) -> Value {
        json!({"tabs":tabs,"panes":panes,"exec":exec,"own_pane":"wM:pT","current_tab":"wA:t1","current_running":false,"observed_at":"21:40:00"})
    }

    #[test]
    fn all_matching_names_and_clean_exec_take_no_space() {
        let shot = snapshot(json!([tab("wA:t1","작업 · PRM FE 이관"), tab("wX:t2","exec · PRM FE 이관"), tab("wM:t3","메인")]),
            json!([pane("wA:p1","wA:t1",Some("작업 · PRM FE 이관"),Some("⠋ 작업 · PRM FE 이관"),Some("claude")),
                   pane("wX:p2","wX:t2",Some("exec · PRM FE 이관"),Some("exec · PRM FE 이관"),None),
                   pane("wX:p3","wX:t2",Some("dev"),Some("npm run dev"),None),
                   pane("wM:p4","wM:t3",Some("아무 이름"),Some("zsh"),None),
                   pane("wM:pT","wA:t1",None,Some("vibe-herdr view"),None)]),
            exec(json!([{"thread_tab_id":"wA:t1","thread_label":"작업 · PRM FE 이관","exec_tab_id":"wX:t2",
                "exec_label":"exec · PRM FE 이관","status":"ok","resident":{"dev":{"pane_id":"wX:p3","terminal_id":"term-wX:p3","alive":true}}}]),
                json!([]), json!([])));
        let report = analyze(&shot, &config());
        assert_eq!(report["mismatches"], json!([]));
        assert_eq!(summary(&report), "");
        let lines = detail_lines(&report, false).join("\n");
        assert!(lines.contains("이름 불일치 없음") && lines.contains("exec 분할 없음") && lines.contains("exec 정리 대상 없음"));
        assert!(lines.contains("현재 스레드 작업 · PRM FE 이관 → 실행 탭 exec · PRM FE 이관 (ok) · 상주 패널 1/1 · 유휴"));
    }

    #[test]
    fn four_reasons_are_classified_with_recommended_commands() {
        let shot = snapshot(json!([tab("wA:t1","작업 · 설정"), tab("wX:t2","exec · 설정")]),
            json!([pane("wA:p1","wA:t1",Some("gpt-5.1-codex"),Some("작업 · 설정"),Some("codex")),
                   pane("wA:p2","wA:t1",Some("설정"),Some("작업 · 설정"),Some("claude")),
                   pane("wX:p3","wX:t2",Some("exec · 설정"),Some("~/Project/vibe"),None),
                   pane("wA:p4","wA:t1",Some("작업 · 다른 이름"),Some("작업 · 설정"),Some("claude")),
                   pane("wA:p5","wA:t1",Some("작업 · 설정"),Some("✳ 이전 제목"),Some("claude")),
                   pane("wA:p6","wA:t1",Some("exec · 설정"),Some("작업 · 설정"),None)]),
            exec(json!([]), json!([]), json!([])));
        let report = analyze(&shot, &config());
        let reasons = report["mismatches"].as_array().unwrap().iter()
            .map(|item| (item["pane_id"].as_str().unwrap().to_owned(), item["reason"].as_str().unwrap().to_owned())).collect::<Vec<_>>();
        assert_eq!(reasons, vec![("wA:p1".into(), MODEL.into()), ("wA:p2".into(), FORMAT.into()), ("wA:p4".into(), DIFFERENT.into()),
            ("wA:p5".into(), DIFFERENT.into()), ("wA:p6".into(), FORMAT.into()), ("wX:p3".into(), SHELL.into())]);
        assert_eq!(summary(&report), "이름 불일치 6");
        let lines = detail_lines(&report, false).join("\n");
        for expected in ["herdr pane rename wA:p1 '작업 · 설정'", "Claude 대화에서 /rename 작업 · 설정",
            "DISABLE_AUTO_TITLE=true", "모델명 잔존 1 · 셸 제목 원복 1 · 라벨 형식 위반 2 · 탭·패널 이름 다름 2",
            "현재 label gpt-5.1-codex · 제목 작업 · 설정 · 기대 작업 · 설정"] {
            assert!(lines.contains(expected), "missing {expected}\n{lines}");
        }
        assert_eq!(shot["tabs"][0]["label"], "작업 · 설정");
    }

    #[test]
    fn broken_tab_labels_are_reported_once_without_judging_their_panes() {
        let shot = snapshot(json!([tab("wA:t1","작업 · "), tab("wA:t2","작업 · claude-opus-4 대화")]),
            json!([pane("wA:p1","wA:t1",Some("x"),Some("y"),None), pane("wA:p2","wA:t2",Some("z"),None,None)]),
            exec(json!([]), json!([]), json!([])));
        let report = analyze(&shot, &config());
        let items = report["mismatches"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!((items[0]["reason"].as_str(), items[1]["reason"].as_str()), (Some(FORMAT), Some(MODEL)));
        assert!(items.iter().all(|item| item["pane_id"].is_null()));
    }

    #[test]
    fn exec_split_cleanup_and_failure_are_distinct() {
        let threads = json!([
            {"thread_tab_id":"wA:t1","thread_label":"작업 · PRM FE 이관","exec_tab_id":"wX:t2","exec_label":"exec · PRM FE 이관","status":"ok","resident":{}},
            {"thread_tab_id":"wA:t9","thread_label":"PRM FE 이관","exec_tab_id":"wX:t3","exec_label":"exec · PRM FE 이관 ·2","status":"orphan","resident":{}},
            {"thread_tab_id":"wA:t8","thread_label":"옛 스레드","exec_tab_id":"wX:t0","exec_label":"exec · 옛 스레드","status":"stale","resident":{}}]);
        let orphans = json!([threads[1].clone()]);
        let unmapped = json!([{"tab_id":"wX:t4","label":"exec · 수동","cwd":"/tmp"}]);
        let shot = snapshot(json!([]), json!([]), exec(threads, orphans, unmapped));
        let report = analyze(&shot, &config());
        assert_eq!(summary(&report), "exec 분할 1 · exec 정리 대상 2");
        let lines = detail_lines(&report, false).join("\n");
        assert!(lines.contains("exec 분할: exec · PRM FE 이관, exec · PRM FE 이관 ·2"));
        assert!(lines.contains("exec 정리 대상 2: 고아 exec · PRM FE 이관 ·2, 미매핑 exec · 수동"));
        let failed = snapshot(json!([tab("wA:t1","작업 · A")]), json!([pane("wA:p1","wA:t1",Some("작업 · A"),Some("작업 · A"),None)]),
            json!({"state":"failed","error":"vibe-terminal exec-tabs: 명령 없음"}));
        let report = analyze(&failed, &config());
        assert_eq!(summary(&report), "exec 조회 실패");
        assert!(detail_lines(&report, false).join("\n").contains("exec 조회 실패 · vibe-terminal exec-tabs"));
        let herdr_failed = json!({"tabs":null,"panes":null,"exec":exec(json!([]), json!([]), json!([]))});
        assert_eq!(summary(&analyze(&herdr_failed, &config())), "이름 조회 실패");
        assert_eq!(summary(&json!({"state":"pending"})), "");
    }

    #[test]
    fn exec_command_fallback_and_invalid_output_never_raise() {
        let missing = json!({"exec_commands":[["/nonexistent/vibe","terminal","exec-tabs"]],"exec_timeout_seconds":1});
        assert_eq!(exec_tabs(&missing)["state"], "failed");
        let fallback = json!({"exec_commands":[["/nonexistent/vibe"],
            ["/bin/echo","{\"threads\":[],\"orphans\":[],\"unmapped\":[]}"]],"exec_timeout_seconds":2});
        let observed = exec_tabs(&fallback);
        assert_eq!(observed["state"], "observed");
        assert_eq!(observed["command"][0], "/bin/echo");
        let invalid = json!({"exec_commands":[["/bin/echo","not json"]],"exec_timeout_seconds":2});
        assert!(exec_tabs(&invalid)["error"].as_str().unwrap().contains("JSON 형식 불일치"));
    }

    #[test]
    fn overlay_wraps_within_width_and_validation_rejects_bad_patterns() -> Result<()> {
        let shot = snapshot(json!([tab("wA:t1","작업 · 아주 긴 작업 이름🙂".repeat(3).as_str())]),
            json!([pane("wA:p1","wA:t1",Some("작업 · 다른"),Some("작업 · 다른"),Some("claude"))]), exec(json!([]), json!([]), json!([])));
        let report = analyze(&shot, &config());
        for width in [1u16, 20, 40, 80] {
            let mut rows = vec![Vec::new(); 6];
            let mut offset = 99;
            overlay(&mut rows, width, 6, &report, &mut offset, true)?;
            for row in &rows {
                assert!(unicode_width::UnicodeWidthStr::width(String::from_utf8(row.clone())?.as_str()) <= usize::from(width));
            }
            assert!(String::from_utf8(rows[5].clone())?.starts_with(&plain("이름 점검 상세", usize::from(width))));
        }
        validate(&config())?;
        assert!(validate(&json!({"model_patterns":["("]})).is_err());
        assert!(validate(&json!({"interval_seconds":1})).is_err());
        assert!(validate(&json!({"color":"\u{1b}[31m"})).is_err());
        validate(&Value::Null)?;
        assert_eq!(clean_title("⠙ ✳ 작업 · A "), "작업 · A");
        Ok(())
    }

    #[test]
    fn refresh_runs_inside_the_loop_and_force_rereads_immediately() {
        fn stub(_: &Value, own: Option<&str>, parent: Option<&str>) -> Value {
            json!({"tabs":[],"panes":[],"exec":{"state":"failed","error":"stub"},"own_pane":own,"current_tab":parent,"observed_at":"2"})
        }
        let mut refresh = NameRefresh::new();
        refresh.collector = stub;
        let config = json!({"interval_seconds":30});
        refresh.next = Instant::now() + Duration::from_secs(60);
        assert!(!refresh.poll(&config, None, None));
        assert!(refresh.pending.is_none());
        let (send, receive) = mpsc::channel();
        send.send(json!({"tabs":[],"panes":[],"exec":{"state":"failed","error":"x"},"observed_at":"1"})).unwrap();
        refresh.pending = Some(receive);
        refresh.force();
        assert!(refresh.poll(&config, Some("own"), Some("parent")));
        assert_eq!(summary(&refresh.report), "exec 조회 실패");
        // 수집 중에 상세를 열었으면 결과를 받은 즉시 다음 수집을 시작한다.
        let pending = refresh.pending.take().expect("forced refresh");
        let next = pending.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((next["own_pane"].as_str(), next["observed_at"].as_str()), (Some("own"), Some("2")));
        assert!(refresh.next > Instant::now() + Duration::from_secs(20));
        // 간격 전에는 다시 수집하지 않는다.
        assert!(!refresh.poll(&config, None, None));
        assert!(refresh.pending.is_none());
    }
}
