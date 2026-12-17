//! Local display transport. Semantic agent state belongs to Herdr.
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
mod bar;
mod dock;
mod actions;
mod slack_mentions;
mod ace_inbox;
mod completion_alert;
mod names;
mod queue;
mod work_list;

fn run(program: &str, args: &[&str], timeout: Duration) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = output
            .take(1_048_576)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let bytes = receiver.recv_timeout(timeout.saturating_sub(start.elapsed()))??;
            if !status.success() {
                return Err(format!("{program}: {status}").into());
            }
            return Ok(String::from_utf8(bytes)?.trim().to_owned());
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, program.to_owned()).into());
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn quick(program: &str, args: &[&str]) -> Option<String> {
    run(program, args, Duration::from_millis(500)).ok()
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

fn hud_adapter() -> PathBuf {
    if let Some(path) = env::var_os("VIBE_HERDR_HUD_ADAPTER") {
        return PathBuf::from(path);
    }
    if let Ok(executable) = env::current_exe().and_then(fs::canonicalize) {
        let bundled = executable.with_file_name("hud.py");
        if bundled.is_file() {
            return bundled;
        }
    }
    home().join(".config/herdr/hud.py")
}

fn string(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").to_owned()
}

fn display_config(path: &Path, embedded: &str) -> Result<Value> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            eprintln!("vibe-herdr: {} 없음 · 내장 호환 설정 사용", path.display());
            embedded.to_owned()
        }
        Err(error) => return Err(format!("{}: {error}", path.display()).into()),
    };
    let config: Value = serde_json::from_str(&raw).map_err(|error| format!("{}: {error}", path.display()))?;
    if !config.is_object() { return Err(format!("{}: 설정은 JSON 객체여야 합니다", path.display()).into()); }
    Ok(config)
}

fn validate_view(config: &Value) -> Result<()> {
    let queue = &config["queue"];
    if queue["heading"].as_str().is_none_or(str::is_empty)
        || !queue["max_rows"].as_u64().is_some_and(|rows| (1..=6).contains(&rows)) {
        return Err("view.json: queue heading/max_rows(1..6)를 확인하세요".into());
    }
    for (key, minimum, maximum) in [("title_max",8,120),("state",4,20),("importance",2,16),("parent",8,80)] {
        if !queue["columns"][key].as_u64().is_some_and(|size| (minimum..=maximum).contains(&size)) {
            return Err(format!("view.json: queue.columns.{key} 범위 {minimum}..{maximum}").into());
        }
    }
    if !queue["columns"]["classification"].is_null()
        && !queue["columns"]["classification"].as_u64().is_some_and(|size| (6..=16).contains(&size)) {
        return Err("view.json: queue.columns.classification 범위 6..16".into());
    }
    if !queue["columns"]["context"].is_null() && !queue["columns"]["context"].is_boolean() {
        return Err("view.json: columns.context는 true 또는 false여야 합니다".into());
    }
    if !queue["columns"]["labels"].as_array().is_some_and(|labels| labels.len() == 5 && labels.iter().all(Value::is_string)) {
        return Err("view.json: columns.labels는 5개 문자열이어야 합니다".into());
    }
    for key in ["heading","selected","current","completed","pending","failed","neutral","detail"] {
        let color = queue["colors"][key].as_str().ok_or("view.json: 색상은 SGR 문자열이어야 합니다")?;
        if color.is_empty() || !color.split(';').all(|part| part.parse::<u8>().is_ok_and(|code| code <= 107)) {
            return Err(format!("view.json: queue.colors.{key}는 0..107 SGR 코드만 지원합니다").into());
        }
    }
    let sections = queue["detail_sections"].as_array().ok_or("view.json: detail_sections 배열이 필요합니다")?;
    let allowed = ["identity","workflow","current_stage","user_report","connection"];
    if sections.len() != allowed.len() || allowed.iter().any(|name| sections.iter().filter(|item| item.as_str() == Some(name)).count() != 1) {
        return Err("view.json: detail_sections는 기존 5개 section을 한 번씩 포함해야 합니다".into());
    }
    if !queue["stage_labels"].as_object().is_some_and(|labels| labels.values().all(Value::is_string)) {
        return Err("view.json: stage_labels는 문자열 매핑이어야 합니다".into());
    }
    let progress = &queue["progress"];
    if !progress.is_null() && (!progress["drop_order"].is_null() && !progress["drop_order"].as_array().is_some_and(|items|
            items.iter().all(|item| matches!(item.as_str(), Some("incomplete" | "ratio"))))
        || !progress["manual_priority_mark"].is_null() && !progress["manual_priority_mark"].is_string()) {
        return Err("view.json: queue.progress.drop_order는 incomplete·ratio 배열, manual_priority_mark는 문자열이어야 합니다".into());
    }
    names::validate(&config["names"])
}

fn load_view() -> Result<Value> {
    let mut config = display_config(&home().join(".config/herdr/view.json"), include_str!("../view.json"))?;
    if config["queue"].is_null() {
        eprintln!("vibe-herdr: 구형 view.json · 내장 queue 표현 설정 사용");
        config["queue"] = serde_json::from_str::<Value>(include_str!("../view.json"))?["queue"].clone();
    }
    validate_view(&config)?;
    Ok(config)
}

fn load_bar(view: &Value) -> Result<Value> {
    let mut config = display_config(&home().join(".config/herdr/bar.json"), include_str!("../bar.json"))?;
    if config["placement"] != "split" || config["direction"] != "down"
        || config["plugin_id"].as_str().is_none_or(str::is_empty)
        || config["entrypoint"].as_str().is_none_or(str::is_empty)
        || !config["pane_border_rows"].as_u64().is_some_and(|rows| rows <= 4)
        || !config["minimum_work_rows"].as_u64().is_some_and(|rows| rows > 0)
        || !config["ratio_limits"]["min"].as_f64().is_some_and(|ratio| ratio > 0.0 && ratio < 1.0)
        || !config["ratio_limits"]["max"].as_f64().is_some_and(|ratio| ratio > config["ratio_limits"]["min"].as_f64().unwrap_or(1.0) && ratio < 1.0) {
        return Err("bar.json: 기존 split/down 배치·높이·비율 설정을 확인하세요".into());
    }
    config["target_content_rows"] = if view["task"]["top_level_bar"] == true {
        json!(work_list::BAR_CONTENT_ROWS)
    } else {
        json!(view["queue"]["max_rows"].as_u64().ok_or("view max_rows 없음")? + 4)
    };
    Ok(config)
}

#[cfg(test)]
fn test_view() -> Value { serde_json::from_str(include_str!("../view.json")).unwrap() }

fn plain(value: &str, width: usize) -> String {
    static CLEAN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = CLEAN.get_or_init(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|#\[[^]]*\]|\p{C}").unwrap());
    let clean = re.replace_all(value, "");
    let mut result = String::new();
    let mut size = 0;
    for c in clean
        .chars()
        .filter(|c| !c.is_control() && c.width().is_some())
    {
        size += c.width().unwrap_or(0);
        if size > width {
            while unicode_width::UnicodeWidthStr::width(result.as_str()) >= width {
                if result.pop().is_none() { break; }
            }
            if width > 0 { result.push('…'); }
            break;
        }
        result.push(c);
    }
    result
}

fn dock(cache: &Path) -> String {
    dock::read(cache)
}

fn metrics() -> Value {
    let cpu = quick("ps", &["-A", "-o", "%cpu="])
        .and_then(|text| {
            text.split_whitespace()
                .map(str::parse::<f64>)
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok()
        })
        .map(|values| {
            format!(
                "CPU~{:.0}%",
                values.iter().sum::<f64>()
                    / thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(1) as f64
            )
        })
        .unwrap_or("CPU?".into());
    let ram = quick("vm_stat", &[])
        .and_then(|text| {
            let page = Regex::new(r"page size of (\d+) bytes")
                .ok()?
                .captures(&text)?[1]
                .parse::<f64>()
                .ok()?;
            let mut count = 0.0;
            for key in [
                "Pages active",
                "Pages wired down",
                "Pages occupied by compressor",
            ] {
                let line = text
                    .lines()
                    .find(|line| line.starts_with(&format!("{key}:")))?;
                count += line
                    .split(':')
                    .nth(1)?
                    .trim()
                    .trim_end_matches('.')
                    .parse::<f64>()
                    .ok()?;
            }
            Some(format!("RAM{:.1}GiB", count * page / 1_073_741_824.0))
        })
        .unwrap_or("RAM?".into());
    let battery = quick("pmset", &["-g", "batt"])
        .and_then(|text| {
            Some(format!(
                "BAT{}%",
                &Regex::new(r"(\d+)%").ok()?.captures(&text)?[1]
            ))
        })
        .unwrap_or("AC/BAT?".into());
    json!({"sys_cpu":cpu,"sys_ram":ram,"sys_battery":battery})
}

fn rpc(method: &str, params: Value) -> Result<Value> {
    rpc_timeout(method, params, Duration::from_millis(300))
}

fn rpc_timeout(method: &str, params: Value, timeout: Duration) -> Result<Value> {
    rpc_on_socket(Path::new(&env::var("HERDR_SOCKET_PATH")?), method, params, timeout)
}

fn rpc_on_socket(socket: &Path, method: &str, params: Value, timeout: Duration) -> Result<Value> {
    let mut client = UnixStream::connect(socket)?;
    client.set_read_timeout(Some(timeout))?;
    client.set_write_timeout(Some(timeout))?;
    writeln!(
        client,
        "{}",
        json!({"id":"vibe-display","method":method,"params":params})
    )?;
    let mut response = String::new();
    BufReader::new(client.take(1_048_576)).read_line(&mut response)?;
    let value: Value = serde_json::from_str(&response)?;
    if value.get("error").is_some() {
        return Err(format!("Herdr: {}", value["error"]).into());
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| "Herdr response missing result".into())
}

fn metadata(method: &str, mut params: Value) -> Result<Value> {
    params["seq"] = json!(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64);
    params["ttl_ms"] = json!(15000);
    rpc(method, params)
}

fn workspace_agent_counts(panes: Option<&Value>) -> Result<HashMap<String, [usize; 5]>> {
    let panes = panes.and_then(|value| value["panes"].as_array()).ok_or("missing pane collection")?;
    let mut counts = HashMap::new();
    for pane in panes {
        let workspace = pane["workspace_id"].as_str().filter(|value| !value.is_empty())
            .ok_or("pane workspace missing")?;
        if pane.get("agent").is_some_and(|value| !value.is_null() && !value.is_string()) {
            return Err("invalid pane agent".into());
        }
        if !pane["agent"].as_str().is_some_and(|agent| !agent.trim().is_empty()) {
            continue;
        }
        let index = match pane["agent_status"].as_str() {
            Some("working") => 0,
            Some("blocked") => 1,
            Some("done") => 2,
            Some("idle") => 3,
            _ => 4,
        };
        counts.entry(workspace.to_owned()).or_insert([0; 5])[index] += 1;
    }
    Ok(counts)
}

fn agent_counts_text(counts: Option<&HashMap<String, [usize; 5]>>, workspace: &str) -> String {
    let Some(counts) = counts else { return "집계 실패".into(); };
    let [working, blocked, done, idle, unknown] = counts.get(workspace).copied().unwrap_or([0; 5]);
    format!("W{working} B{blocked} D{done} I{idle} ?{unknown}")
}

#[cfg(test)]
mod workspace_agent_count_tests {
    use super::*;

    #[test]
    fn recognized_agent_states_are_grouped_once_and_shells_are_excluded() {
        let snapshot = json!({"panes":[
            {"workspace_id":"a","agent":"codex","agent_status":"working"},
            {"workspace_id":"a","agent":"claude","agent_status":"blocked"},
            {"workspace_id":"a","agent":"codex","agent_status":"done"},
            {"workspace_id":"a","agent":"codex","agent_status":"idle"},
            {"workspace_id":"a","agent":"codex","agent_status":"unknown"},
            {"workspace_id":"a","agent":"codex","agent_status":"future-state"},
            {"workspace_id":"a","agent_status":"unknown"},
            {"workspace_id":"a","agent":" ","agent_status":"working"},
            {"workspace_id":"b","agent":"codex","agent_status":"idle"}
        ]});
        let counts = workspace_agent_counts(Some(&snapshot)).unwrap();
        assert_eq!(counts["a"], [1, 1, 1, 1, 2]);
        assert_eq!(counts["b"], [0, 0, 0, 1, 0]);
        assert_eq!(agent_counts_text(Some(&counts), "a"), "W1 B1 D1 I1 ?2");
        assert_eq!(agent_counts_text(Some(&counts), "empty"), "W0 B0 D0 I0 ?0");
    }

    #[test]
    fn collection_failure_is_not_zero_and_missing_status_is_unknown() {
        for snapshot in [None, Some(json!({})), Some(json!({"panes":[{}]})),
                         Some(json!({"panes":[{"workspace_id":"a","agent":1}]}))] {
            assert!(workspace_agent_counts(snapshot.as_ref()).is_err());
        }
        assert_eq!(agent_counts_text(None, "a"), "집계 실패");
        let empty = workspace_agent_counts(Some(&json!({"panes":[]}))).unwrap();
        assert_eq!(agent_counts_text(Some(&empty), "a"), "W0 B0 D0 I0 ?0");
        let unknown = workspace_agent_counts(Some(&json!({"panes":[{"workspace_id":"a","agent":"codex"}]}))).unwrap();
        assert_eq!(agent_counts_text(Some(&unknown), "a"), "W0 B0 D0 I0 ?1");
    }

    #[test]
    fn compact_counts_fit_narrow_sidebar_and_large_values_truncate_safely() {
        let counts = HashMap::from([("a".into(), [1, 2, 3, 4, 5]), ("large".into(), [123; 5])]);
        let summary = agent_counts_text(Some(&counts), "a");
        assert_eq!(UnicodeWidthStr::width(summary.as_str()), 14);
        assert_eq!(plain(&summary, 16), summary);
        let large = plain(&agent_counts_text(Some(&counts), "large"), 16);
        assert!(UnicodeWidthStr::width(large.as_str()) <= 16);
        assert!(large.ends_with('…'));
    }
}

fn refresh_status(tokens: &Value, panes: Option<&Value>) -> Result<()> {
    let counts = workspace_agent_counts(panes).ok();
    let workspaces = rpc("workspace.list", json!({}))?;
    for workspace in workspaces["workspaces"]
        .as_array()
        .ok_or("missing workspaces")?
    {
        let mut workspace_tokens = tokens.clone();
        workspace_tokens["agent_counts"] = json!(agent_counts_text(counts.as_ref(), workspace["workspace_id"].as_str().unwrap_or("")));
        metadata(
            "workspace.report_metadata",
            json!({"workspace_id":workspace["workspace_id"],
            "source":"vibe:status","tokens":workspace_tokens}),
        )?;
    }
    Ok(())
}

fn refresh_paths(mut result: Value) -> Result<Value> {
    let named = rpc("agent.list", json!({})).unwrap_or_default();
    let home = home().to_string_lossy().into_owned();
    for pane in result["panes"].as_array_mut().ok_or("missing panes")? {
        let agent = string(pane, "agent");
        if agent.is_empty() {
            continue;
        }
        let role = pane["label"].as_str().filter(|value| !value.trim().is_empty())
            .or_else(|| named["agents"].as_array()?.iter().find(|entry|
                entry["pane_id"] == pane["pane_id"] && entry["terminal_id"] == pane["terminal_id"]
                && entry["agent"] == pane["agent"])?["name"].as_str())
            .filter(|value| !value.trim().is_empty()).map(str::to_owned);
        pane["sidebar_role"] = json!(role);
        let cwd = pane["foreground_cwd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| pane["cwd"].as_str())
            .unwrap_or("");
        if cwd.is_empty() {
            continue;
        }
        let path = if cwd == home || cwd.starts_with(&format!("{home}/")) {
            format!("~{}", &cwd[home.len()..])
        } else {
            cwd.into()
        };
        let title = if agent == "codex" {
            let git = quick("git", &["-C", cwd, "rev-parse", "--path-format=absolute", "--git-common-dir", "--abbrev-ref", "HEAD"]).unwrap_or_default();
            let (common, branch) = git.split_once('\n').unwrap_or(("", ""));
            let branch = if branch == "HEAD" { "" } else { branch };
            let native = pane["terminal_title_stripped"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| pane["terminal_title"].as_str())
                .unwrap_or("");
            let details = native.split_once(" | ").map(|(_, s)| s).unwrap_or("");
            let details = if branch.is_empty() {
                details
            } else {
                details
                    .strip_prefix(&format!("{branch} | "))
                    .unwrap_or(details)
            };
            let (model, task) = details.split_once(" | ").unwrap_or((details, ""));
            let title = format!(
                "{path} | {} | {} | {}",
                if branch.is_empty() { "-" } else { branch },
                if model.is_empty() {
                    "모델 미확인"
                } else {
                    model
                },
                if task.is_empty() {
                    "작업 제목 미확인"
                } else {
                    task
                }
            );
            if let Some(root) = Path::new(common).parent().filter(|_| Path::new(common).file_name().is_some_and(|name| name == ".git")) {
                pane["project_root"] = json!(root);
            }
            title
        } else {
            format!("{agent} · {path}")
        };
        metadata(
            "pane.report_metadata",
            json!({"pane_id":pane["pane_id"],"source":"vibe:project",
            "agent":agent,"title":title,"tokens":{"project_path":path,
            "sidebar_role":role.as_deref().unwrap_or("역할 미지정")}}),
        )?;
    }
    Ok(result)
}

fn hud(panes: Option<&Value>, generation: Option<u64>) {
    let (Some(panes), Some(generation)) = (panes.and_then(|result| result["panes"].as_array()), generation) else { return; };
    let agents: Vec<_> = panes.iter().filter(|pane| pane["agent"].as_str().is_some_and(|agent| !agent.is_empty()))
        .map(|pane| json!({"pane_id":pane["pane_id"], "workspace_id":pane["workspace_id"],
            "terminal_id":pane["terminal_id"], "agent":pane["agent"], "agent_session":pane["agent_session"],
            "agent_status":pane["agent_status"], "cwd":pane["cwd"], "foreground_cwd":pane["foreground_cwd"],
            "terminal_title_stripped":pane["terminal_title_stripped"], "terminal_title":pane["terminal_title"],
            "project_root":pane["project_root"], "sidebar_role":pane["sidebar_role"],
            "title":pane["title"]})).collect();
    if agents.is_empty() { return; }
    // The dashboard exposes its configured storage contract as a Python API.
    // Keep its exact identity checks there; no legacy-file fallback in Rust.
    let script = hud_adapter();
    if let Some(path) = script.to_str() {
        let snapshot = json!({"generation":generation,"panes":agents}).to_string();
        let _ = run("python3", &["-B", path, "--sidebar", &snapshot], Duration::from_secs(2));
    }
}

fn status(sidebar_only: bool) {
    let cache = env::var_os("VIBE_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or(home().join(".cache/vibe"));
    let notifications = dock(&cache);
    let mut tokens = metrics();
    tokens["sys_notifications"] = json!(if notifications.starts_with("알림") {
        notifications.clone()
    } else {
        format!("알림 {notifications}")
    });
    tokens["sys_datetime"] = json!(quick("date", &["+%Y-%m-%d %H:%M"]).unwrap_or("시각?".into()));
    let panes = rpc("pane.list", json!({})).ok();
    let _ = refresh_status(&tokens, panes.as_ref());
    let generation = env::var("HERDR_SOCKET_PATH")
        .ok()
        .and_then(|path| fs::metadata(path).ok())
        .map(|meta| meta.ino());
    let panes = panes.and_then(|panes| refresh_paths(panes).ok());
    hud(panes.as_ref(), generation);
    if !sidebar_only {
        println!(
            "{notifications} · {} {} {}",
            tokens["sys_cpu"].as_str().unwrap(),
            tokens["sys_ram"].as_str().unwrap(),
            tokens["sys_battery"].as_str().unwrap()
        );
    }
}

fn hs_cli() -> Result<String> {
    for root in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let path = root.join("hs");
        if path.is_file() {
            return Ok(path.to_string_lossy().into_owned());
        }
    }
    for root in [home().join("Applications"), PathBuf::from("/Applications")] {
        let path = root.join("Hammerspoon.app/Contents/Frameworks/hs/hs");
        if path.is_file() {
            return Ok(path.to_string_lossy().into_owned());
        }
    }
    Err("Hammerspoon CLI missing: brew install --cask hammerspoon".into())
}

fn notify(test: Option<&str>) -> Result<()> {
    let payload = if let Some(status) = test {
        if !["done", "blocked"].contains(&status) {
            return Err("test status must be done or blocked".into());
        }
        json!({"status":status,"text":"상단 중앙 알림 연결 테스트"})
    } else {
        let event: Value = serde_json::from_str(&env::var("HERDR_PLUGIN_EVENT_JSON")?)?;
        let data = &event["data"];
        let status = string(data, "agent_status");
        if !["done", "blocked"].contains(&status.as_str()) {
            return Ok(());
        }
        let context: Value =
            serde_json::from_str(&env::var("HERDR_PLUGIN_CONTEXT_JSON").unwrap_or("{}".into()))?;
        if status == "done" {
            return show_alert(&completion_alert::payload(data, &context));
        }
        let choose = |a: &Value, b: &Value| {
            a.as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| b.as_str())
                .unwrap_or("")
                .to_owned()
        };
        let location = [
            choose(&context["workspace_label"], &data["workspace_id"]),
            string(data, "pane_id"),
            choose(&data["display_agent"], &data["agent"]),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let title = choose(&data["title"], &context["tab_label"])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        json!({"status":status,"text":format!("{location}\n{title}").chars().take(300).collect::<String>()})
    };
    show_alert(&payload)
}

fn show_alert(payload: &Value) -> Result<()> {
    let encoded = serde_json::to_vec(payload)?
        .iter()
        .map(|byte| format!("\\{byte:03}"))
        .collect::<String>();
    let code = format!("local id = vibeHerdrAlert(hs.json.decode(\"{encoded}\")) return id");
    let receipt = run(&hs_cli()?, &["-c", &code], Duration::from_secs(5))?;
    let id = receipt
        .lines()
        .last()
        .ok_or("Hammerspoon did not acknowledge the alert")?;
    if !Regex::new(
        r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$",
    )?
    .is_match(id)
    {
        return Err("Hammerspoon response is not a UUID".into());
    }
    println!("{id}");
    Ok(())
}

fn usage() -> Result<()> {
    use fs2::FileExt;
    let cache = env::var_os("VIBE_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or(home().join(".cache/vibe"));
    fs::create_dir_all(&cache)?;
    let path = cache.join("herdr-codexbar.json");
    let saved: Value = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(json!({}));
    let age = now() - saved["at"].as_f64().unwrap_or(0.0);
    if (0.0..60.0).contains(&age) && saved["label"].is_string() {
        println!("{}", string(&saved, "label"));
        return Ok(());
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join("herdr-codexbar.lock"))?;
    if lock.try_lock_exclusive().is_err() {
        println!("CB?조회중");
        return Ok(());
    }
    let binary = env::var("CODEXBAR_CLI")
        .unwrap_or("/Applications/CodexBar.app/Contents/Helpers/CodexBarCLI".into());
    let mut label = match run(
        &binary,
        &[
            "usage",
            "--provider",
            "codex",
            "--source",
            "cli",
            "--format",
            "json",
            "--no-credits",
        ],
        Duration::from_secs(8),
    ) {
        Ok(text) => match serde_json::from_str::<Vec<Value>>(&text) {
            Ok(items) => items
                .iter()
                .find_map(|item| {
                    if item["provider"] != "codex"
                        || item["error"].as_bool() == Some(true)
                        || item["error"].as_str().is_some_and(|s| !s.is_empty())
                    {
                        return None;
                    }
                    let values = [("primary", "5h"), ("secondary", "주")]
                        .iter()
                        .filter_map(|(key, name)| {
                            let percent = item["usage"][key]["usedPercent"].as_f64()?;
                            if !(0.0..=100.0).contains(&percent) {
                                return None;
                            }
                            Some(format!("{name}{}%", 100.0 - percent))
                        })
                        .collect::<Vec<_>>();
                    if values.is_empty() {
                        None
                    } else {
                        Some(format!("Codex {}", values.join("/")))
                    }
                })
                .unwrap_or("CB?데이터없음".into()),
            Err(_) => "CB?조회실패".into(),
        },
        Err(error) => match error.downcast_ref::<io::Error>().map(io::Error::kind) {
            Some(io::ErrorKind::NotFound) => "CB?미설치".into(),
            Some(io::ErrorKind::TimedOut) => "CB?시간초과".into(),
            _ => "CB?조회실패".into(),
        },
    };
    let success = label.starts_with("Codex ");
    let good_at = if success {
        json!(now())
    } else {
        saved["good_at"].clone()
    };
    let good_label = if success {
        json!(label)
    } else {
        saved["good_label"].clone()
    };
    if !success {
        if let (Some(at), Some(text)) = (good_at.as_f64(), good_label.as_str()) {
            let age = (now() - at).max(0.0) as u64;
            label = if age <= 300 {
                format!("{text}~{age}s")
            } else {
                format!("CB 오래됨({age}s)")
            };
        }
    }
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    write!(
        file,
        "{}",
        json!({"at":now(),"label":label,"good_at":good_at,"good_label":good_label})
    )?;
    fs::rename(temporary, path)?;
    println!("{label}");
    Ok(())
}

fn renew_scope(path: &Path, saved: &Value, live: &Value) -> Result<()> {
    use fs2::FileExt;
    use std::os::unix::fs::OpenOptionsExt;
    let guard = std::fs::File::open(path)?;
    guard.try_lock_exclusive()?;
    if !same_location(saved, live) || saved_scope(path)? != *saved {
        return Err("scope changed during renewal".into());
    }
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
    let result = (|| -> Result<()> {
        write!(file, "{live}")?;
        if subagent_scope(&string(live,"parent_pane"), &string(live,"view_pane"), &string(live,"api_url"))? != *live {
            return Err("parent changed during renewal".into());
        }
        std::fs::rename(&temp, path)?;
        let _ = std::fs::remove_file(path.with_extension("observation.json"));
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(temp); }
    result
}

fn popup_options(args: &[String]) -> Result<Option<(String, String)>> {
    match args {
        [] => Ok(None),
        [flag, pane] if flag == "--parent-pane" && !pane.is_empty() =>
            Ok(Some((pane.clone(), env::var("VIBE_SUBAGENTS_API_URL").unwrap_or_default()))),
        [flag, pane, api, url] if flag == "--parent-pane" && !pane.is_empty() && api == "--api-url" =>
            Ok(Some((pane.clone(), url.clone()))),
        _ => Err("사용법: status-popup [--parent-pane <pane-id> [--api-url <loopback dashboard URL>]]".into()),
    }
}

fn view_pane() -> Option<String> {
    env::var("HERDR_PANE_ID").ok().filter(|v| !v.is_empty()).or_else(|| {
        let context: Value = serde_json::from_str(&env::var("HERDR_PLUGIN_CONTEXT_JSON").ok()?).ok()?;
        context["pane_id"].as_str().filter(|v| !v.is_empty()).map(str::to_owned)
    })
}

fn scope_path(pane: &str) -> Result<PathBuf> {
    if !pane.chars().all(|c| c.is_ascii_alphanumeric() || ":-_".contains(c)) || pane.is_empty() {
        return Err("invalid pane ID".into());
    }
    let socket = PathBuf::from(env::var("HERDR_SOCKET_PATH")?);
    Ok(socket.with_extension(format!("vibe-subagents-{}-{pane}.json", fs::metadata(&socket)?.ino())))
}

fn subagent_scope(parent_id: &str, pane_id: &str, api_url: &str) -> Result<Value> {
    scope_for_image(parent_id, pane_id, api_url, &env::current_exe()?.canonicalize()?)
}

fn scope_for_image(parent_id: &str, pane_id: &str, api_url: &str, executable: &Path) -> Result<Value> {
    let socket = PathBuf::from(env::var("HERDR_SOCKET_PATH")?);
    let generation = fs::metadata(&socket)?.ino();
    let parent = rpc_timeout("pane.get", json!({"pane_id":parent_id}), Duration::from_millis(500))?["pane"].clone();
    let pane = rpc_timeout("pane.get", json!({"pane_id":pane_id}), Duration::from_millis(500))?["pane"].clone();
    if parent_id == pane_id || parent["pane_id"] != parent_id || pane["pane_id"] != pane_id
        || !matches!(parent["agent"].as_str(), Some("codex" | "claude" | "agy"))
        || parent["tab_id"].is_null() || parent["workspace_id"].is_null() || parent["tab_id"] != pane["tab_id"]
        || parent["workspace_id"] != pane["workspace_id"] || parent["terminal_id"].as_str().is_none()
        || pane["terminal_id"].as_str().is_none() || fs::metadata(&socket)?.ino() != generation {
        return Err("parent pane scope is not connected to this TUI".into());
    }
    let agent = string(&parent, "agent");
    let session = &parent["agent_session"];
    if !session.is_null() && (session["agent"] != agent || session["kind"] != "id"
        || !(session["source"] == format!("herdr:{agent}") || agent == "agy" && session["source"] == "herdr:antigravity_cli")
        || !Regex::new(r"^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$")?.is_match(&string(session, "value"))) {
        return Err("missing official parent identity".into());
    }
    let info = rpc_timeout("pane.process_info", json!({"pane_id":parent_id}), Duration::from_millis(500))?;
    let processes = info["process_info"]["foreground_processes"].as_array().ok_or("missing parent processes")?;
    let pids = processes
        .iter().filter(|p| Path::new(p["name"].as_str().unwrap_or("")).file_name().is_some_and(|v| matches!(v.to_str(), Some("codex" | "claude" | "agy"))))
        .filter_map(|p| p["pid"].as_u64()).collect::<Vec<_>>();
    if pids.len() != 1 || !processes.iter()
        .any(|p| p["pid"] == pids[0] && Path::new(&string(p,"name")).file_name() == Some(agent.as_ref())) {
        return Err("parent AI process is not unique or changed".into());
    }
    let parent_stamp = run("ps", &["-p", &pids[0].to_string(), "-o", "lstart=", "-o", "comm="], Duration::from_millis(300))?;
    if parent_stamp.is_empty() { return Err("parent Codex process ended".into()); }
    let view_info = rpc_timeout("pane.process_info", json!({"pane_id":pane_id}), Duration::from_millis(500))?;
    let view_processes = view_info["process_info"]["foreground_processes"].as_array().ok_or("missing TUI processes")?;
    let view_pids = view_processes.iter().filter(|process| {
        let Some(argv) = process["argv"].as_array() else { return false; };
        let Some(first) = argv.first().and_then(Value::as_str) else { return false; };
        let path = if Path::new(first).is_absolute() { PathBuf::from(first) }
            else { PathBuf::from(string(process,"cwd")).join(first) };
        path.canonicalize().is_ok_and(|path| path == executable)
            && argv.get(1).and_then(Value::as_str) == Some("status-popup")
    }).filter_map(|process| process["pid"].as_u64()).collect::<Vec<_>>();
    if view_pids.len() != 1 { return Err("TUI process is not ready or unique; no scope was installed".into()); }
    if fs::metadata(&socket)?.ino() != generation { return Err("socket changed".into()); }
    Ok(json!({"parent_pane":parent_id,"view_pane":pane_id,"view_terminal":pane["terminal_id"],
        "parent_terminal":parent["terminal_id"],"parent_session":parent["agent_session"],
        "parent_cli_pids":pids,"parent_stamp":parent_stamp,"socket_generation":generation,"api_url":api_url,"view_pid":view_pids[0]}))
}

fn saved_scope(path: &Path) -> Result<Value> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.uid() != fs::metadata(home())?.uid()
        || metadata.permissions().mode() & 0o777 != 0o600 || metadata.len() > 16384 {
        return Err("unsafe TUI scope".into());
    }
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

fn same_location(saved: &Value, live: &Value) -> bool {
    ["parent_pane","parent_terminal","view_pane","view_terminal","view_pid","socket_generation","api_url"]
        .iter().all(|&key| !saved[key].is_null() && saved[key] == live[key])
}

fn live_scope(pane: &str, options: Option<&(String,String)>, path: Option<&Path>) -> Result<Value> {
    let live = if let Some((parent,url)) = options {
        subagent_scope(parent, pane, url)?
    } else {
        let path = path.ok_or("missing scope path")?;
        let saved = saved_scope(path)?;
        if saved["view_pane"] != pane || saved["view_pid"] != std::process::id() {
            return Err("different TUI".into());
        }
        let current = subagent_scope(saved["parent_pane"].as_str().ok_or("missing parent")?, pane,
            saved["api_url"].as_str().ok_or("missing URL")?)?;
        if !same_location(&saved, &current) { return Err("scope location changed".into()); }
        if saved != current {
            renew_scope(path, &saved, &current)?;
        }
        let mut current = current;
        current["scope_inode"] = json!(fs::symlink_metadata(path)?.ino());
        current
    };
    if live["view_pid"] != std::process::id() { return Err("different TUI".into()); }
    Ok(live)
}

fn subagent_line(scope: &mut Value, style: &Value) -> String {
    if scope["view_pid"].as_u64() != Some(u64::from(std::process::id())) {
        return "서브 TUI 연결 미확인".into();
    }
    scope["http_timeout_seconds"] = style["subagents"]["http_timeout_seconds"].clone();
    let script = hud_adapter();
    let python = home().join(string(&style["subagents"], "python_relative_path"));
    let result = (|| -> Result<Value> {
        let raw = run(python.to_str().ok_or("invalid adapter Python path")?, &["-B", script.to_str().ok_or("invalid adapter path")?,
            "--subagents", &scope.to_string()], Duration::from_secs(style["subagents"]["adapter_timeout_seconds"].as_u64().unwrap_or(3)))?;
        Ok(serde_json::from_str(&raw)?)
    })();
    let Ok(result) = result else { return "서브 조회 실패".into(); };
    if !result["binding"].is_null() && scope["binding"].is_null() {
        scope["binding"] = result["binding"].clone();
    }
    match result["state"].as_str() {
        Some("parent_unbound") => return "서브 부모 대화 미연결".into(),
        Some("unconnected") => return "서브 연결 불일치".into(),
        Some("observed") => {},
        _ => return "서브 조회 실패".into(),
    }
    let ttl = style["subagents"]["ttl_seconds"].as_f64().unwrap_or(60.0);
    let age = result["age"].as_f64().unwrap_or(f64::INFINITY);
    let Some(running) = result["data"]["running"].as_array() else { return "서브 조회 실패".into(); };
    let limit = style["subagents"]["max_agents"].as_u64().unwrap_or(2) as usize;
    let id_chars = style["subagents"]["id_chars"].as_u64().unwrap_or(8) as usize;
    let agent_label = |agent: &Value| {
        let role = agent["agent_name"].as_str().filter(|v| !v.is_empty())
            .or_else(|| agent["agent_type"].as_str().filter(|v| !v.is_empty())).unwrap_or("역할 미확인");
        let id = agent["agent_id"].as_str().unwrap_or("?");
        let suffix = id.chars().rev().take(id_chars).collect::<String>().chars().rev().collect::<String>();
        format!("{}#{}", plain(role, 20), suffix)
    };
    let labels = running.iter().take(limit).map(agent_label).collect::<Vec<_>>().join(" · ");
    if age < 0.0 || age > ttl {
        return if labels.is_empty() { "서브 현재 관측 오래됨".into() }
            else { format!("서브 현재 관측 오래됨 · {labels}") };
    }
    let current_provider = result["data"]["observation"]["kind"] == "codex-app-server";
    if !current_provider {
        return if running.is_empty() { "서브 현재 관측 없음".into() }
            else { format!("서브 과거 실행 관측 {} · {labels}", running.len()) };
    }
    let Some(recent) = result["data"]["recent"].as_array() else { return "서브 조회 실패".into(); };
    let recent_status = |agent: &Value| match agent["state"].as_str() {
        Some("idle") => "유휴",
        Some("notLoaded") => "미적재",
        Some("systemError") => "오류",
        _ => "상태 미확인",
    };
    let mut summary = if running.is_empty() { "서브 실행 0".to_owned() }
        else { format!("서브 실행 관측 {}", running.len()) };
    let recent_count = result["data"]["counts"]["recent"].as_u64().unwrap_or(0).max(recent.len() as u64);
    let limited = recent_count > recent.len() as u64;
    for label in ["유휴", "미적재", "오류", "상태 미확인"] {
        let count = recent.iter().filter(|agent| recent_status(agent) == label).count();
        if count > 0 { summary.push_str(&format!(" · {label}{}{count}", if limited { "≥" } else { " " })); }
    }
    if !labels.is_empty() { summary.push_str(&format!(" · {labels}")); }
    for agent in recent.iter().take(limit.saturating_sub(running.len())) {
        summary.push_str(&format!(" · {} {}", recent_status(agent), agent_label(agent)));
    }
    let hidden = (running.len() as u64 + recent_count).saturating_sub(limit as u64);
    if hidden > 0 { summary.push_str(&format!(" · +{hidden}")); }
    summary
}

fn queue_display_snapshot(raw: &str) -> Value {
    let mut snapshot = serde_json::from_str::<Value>(raw).ok().filter(Value::is_object)
        .unwrap_or_else(|| json!({"state":"failed"}));
    if snapshot["view"].is_null() { snapshot["view"] = json!("queue"); }
    snapshot
}

fn task_observation(scope: Option<&mut Value>, style: &Value) -> Value {
    let Some(scope) = scope else { return json!({"state":"unconnected","reason":"공식 부모 연결 미확인"}); };
    if scope["view_pid"].as_u64() != Some(u64::from(std::process::id())) {
        return json!({"state":"unconnected","reason":"현재 TUI scope 아님"});
    }
    scope["queue_timeout_seconds"] = style["task"]["queue_timeout_seconds"].clone();
    if style["task"]["top_level_bar"] == true {
        scope["defer_task_results"] = json!(true);
    }
    // view.json task.engine: "rust" uses queue.rs; anything else keeps the hud.py adapter (rollback).
    let mut result = if style["task"]["engine"] == "rust" {
        queue::observe(scope)
    } else {
        let script = hud_adapter();
        let python = home().join(string(&style["subagents"], "python_relative_path"));
        let raw = (|| -> Result<String> {
            run(python.to_str().ok_or("invalid adapter Python path")?,
                &["-B", script.to_str().ok_or("invalid adapter path")?, "--current-task", &scope.to_string()],
                Duration::from_secs(style["task"]["adapter_timeout_seconds"].as_u64().unwrap_or(6)))
        })();
        queue_display_snapshot(raw.as_deref().unwrap_or(""))
    };
    if result["state"] == "failed" && result["view"] == "queue" {
        result["view"] = json!("unified");
        result["read_only"] = json!(true);
    }
    if !result["binding"].is_null() && scope["binding"].is_null() {
        scope["binding"] = result["binding"].clone();
    }
    result
}

const QUEUE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

struct QueueRefresh {
    pending: Option<Receiver<Value>>,
    next: Instant,
    default_definition: Value,
}

impl QueueRefresh {
    fn rebind(&mut self, scope: &mut Option<Value>, live: Option<Value>, task: &mut Value) -> bool {
        if *scope == live { return false; }
        // Dropping the receiver also rejects late read-only replies with no binding.
        *self = Self::new();
        *scope = live;
        *task = json!({"state":"unconnected","reason":"공식 부모 연결 미확인"});
        true
    }

    fn new() -> Self {
        Self { pending: None, next: Instant::now(), default_definition: Value::Null }
    }

    fn poll(&mut self, scope: Option<&mut Value>, style: &Value, task: &mut Value) -> bool {
        let Some(scope) = scope else { return false };
        let received = self.pending.as_ref().map(Receiver::try_recv);
        let mut changed = false;
        match received {
            Some(Ok(snapshot)) => {
                self.pending = None;
                if matches!(snapshot["state"].as_str(), Some("observed" | "transient_failure"))
                    && snapshot["read_only"] != true
                    && !scope["binding"].is_null() && snapshot["binding"] != scope["binding"]
                {
                    *task = json!({"state":"unconnected","reason":"큐 조회 중 부모 연결 변경"});
                    self.default_definition = Value::Null;
                } else if snapshot["state"] == "transient_failure" && task["state"] == "observed"
                    && ((!snapshot["binding"].is_null() && snapshot["binding"] == task["binding"]
                        && snapshot["binding"] == scope["binding"])
                        || (snapshot["view"] == "unified" && task["view"] == "unified"
                            && snapshot["read_only"] == true && task["read_only"] == true))
                {
                    changed = task["stale"] != true;
                    task["stale"] = json!(true);
                    return changed;
                } else {
                    if snapshot["state"] == "observed" {
                        if snapshot["read_only"] != true {
                            scope["binding"] = snapshot["binding"].clone();
                        }
                        self.default_definition = snapshot["queue_default_definition"].clone();
                    } else {
                        self.default_definition = Value::Null;
                    }
                    *task = snapshot;
                }
                changed = true;
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.pending = None;
                self.default_definition = Value::Null;
                *task = json!({"state":"failed", "view":"unified", "read_only":true});
                changed = true;
            }
            _ => {}
        }
        if self.pending.is_none() && Instant::now() >= self.next {
            let (send, receive) = mpsc::channel();
            let mut scope = scope.clone();
            scope["queue_default_definition"] = self.default_definition.clone();
            let style = style.clone();
            self.pending = Some(receive);
            self.next = Instant::now() + if style["task"]["top_level_bar"] == true {
                Duration::from_secs(20)
            } else { QUEUE_REFRESH_INTERVAL };
            thread::spawn(move || {
                let _ = send.send(task_observation(Some(&mut scope), &style));
            });
        }
        changed
    }
}

fn refresh_selection(task: &Value, top: bool, selected: &mut Option<i64>) -> bool {
    if task["state"] != "observed" { return selected.take().is_some(); }
    let Some(records) = task["records"].as_array() else { return false; };
    let missing = !records.iter().any(|row| row["id"].as_i64() == *selected);
    if top || missing {
        *selected = records.first().and_then(|row| row["id"].as_i64());
    }
    missing
}

fn hide_confirmed(task: &mut Value, confirmed: &[(i64, String)]) {
    let Some(records) = task["records"].as_array_mut() else { return; };
    let count = records.len();
    records.retain(|row| !confirmed.iter().any(|(id, token)|
        row["id"].as_i64() == Some(*id) && row["completion_token"].as_str() == Some(token)));
    if count != records.len() {
        let total = records.len();
        let pending = records.iter().filter(|row| row["needs_review"] == true).count();
        task["total"] = json!(total);
        task["review_count"] = json!(pending);
    }
}

fn task_line(task: &Value, style: &Value) -> String {
    match task["state"].as_str() {
        Some("parent_unbound") => return "작업 thread 부모 미연결 · t 상세".into(),
        Some("unconnected") => return "작업 thread 연결 불일치/미확인 · t 상세".into(),
        Some("observed") => {},
        _ => return "작업 thread 조회 실패 · 현재 상태 미확인 · t 상세".into(),
    }
    let thread = if task["read_only"] == true { "공개 큐 조회 전용".into() }
        else { task["thread"].as_str().unwrap_or("?").chars().take(8).collect::<String>() };
    let at = task["observed_at"].as_str().unwrap_or("미확인");
    let at = at.get(11..19).unwrap_or(at);
    if task["stale"] == true {
        return format!("큐 갱신 실패 · 마지막 조회 {at} · t 상세");
    }
    let Some(record) = task["records"].as_array().and_then(|records| records.first()) else {
        let count = task["requests"].as_array().map_or(0, Vec::len);
        return format!("작업 thread {thread} · 요청 {count} · 선택/진척 미확인 · 확인 {at} · t 상세");
    };
    let stage = record["stage"].as_str().map(stage_label).unwrap_or("세부단계 미기록");
    let freshness = match record["updated_age"].as_f64() {
        Some(age) if age < 0.0 || age > style["task"]["stale_seconds"].as_f64().unwrap_or(60.0) => " · 기록 오래됨",
        None => " · 기록 갱신시각 미확인",
        _ => "",
    };
    format!("작업 {thread}/#{} · 확인 {at} · {stage} · {}{freshness} · {} · t 상세",
        record["id"], string(record, "state"), plain(&string(record, "goal"), 40))
}

const TASK_DETAIL_BUTTON: &str = "[t 작업 상세]";

fn stage_label(id: &str) -> &str {
    match id {
        "intake" => "접수", "requirements" => "요구", "plan" => "계획", "test_design" => "테스트",
        "implement" => "실행", "verify" => "검증", "report" => "보고", "publish" => "저장·배포",
        "local_verify" => "로컬 검증", "deploy_prepare" => "배포 준비", "deploy" => "배포",
        "request_review" => "운영 확인 요청", "requester_confirm" => "요청자 확인", _ => id,
    }
}

fn stage_diagram(record: &Value, compact: bool) -> String {
    if record["queue_status"] == "done" && matches!(record["stage_definition"].as_str(), Some("default" | "undefined")) && record["stage"].is_null()
        && record["stages"].as_array().is_none_or(Vec::is_empty) {
        return "작업 완료 · 과거 단계 기록 없음".into();
    }
    if record["queue_status"] == "queued" && record["stage_definition"] == "undefined" {
        return "착수 전 · 단계 기록 없음".into();
    }
    if record["stage_definition"] != "observed" && record["stage_definition"] != "default" {
        return if record["stage_definition"] == "mismatch" { "단계 정의/실행 판본 미확인" } else { "단계 미정의" }.into();
    }
    let diagram = record["stages"].as_array().into_iter().flatten().map(|stage| {
        let id = string(stage, "id");
        let label = record["display_stage_labels"][&id].as_str().unwrap_or_else(|| stage_label(&id));
        let (mark, state) = match stage["state"].as_str() {
            Some("completed") => ("✓", "완료"), Some("current") => ("●", "진행"),
            Some("recorded") => ("◇", "현재 단계"),
            Some("blocked") => ("Ⅱ", "대기"), Some("failed") => ("!", "실패"),
            Some("not_applicable") => ("—", "해당 없음"),
            Some("waiting") => ("○", "예정"), _ => ("?", "미확인"),
        };
        if compact { format!("[{mark} {label}]") } else { format!("[{mark} {label} {state}]") }
    }).collect::<Vec<_>>().join(" → ");
    if !compact && record["stage_definition"] == "default" {
        format!("공통 기준 · 실제 단계 기록 없음 · {diagram}")
    } else { diagram }
}

fn list_stage_diagram(record: &Value, width: usize) -> String {
    let diagram = stage_diagram(record, true);
    if diagram.width() <= width || record["stage_definition"] != "observed" {
        return diagram;
    }
    let Some(stage) = record["stage"].as_str() else { return diagram; };
    let active = record["stages"].as_array().into_iter().flatten()
        .find(|entry| entry["id"] == stage);
    let state = match active.and_then(|entry| entry["state"].as_str()) {
        Some("completed") => "✓",
        Some("current") => "●",
        Some("recorded") => "◇",
        Some("blocked") => "Ⅱ",
        Some("failed") => "!",
        Some("not_applicable") => "—",
        _ => "?",
    };
    format!("[{state} {}] · {diagram}", record["display_stage_labels"][stage].as_str().unwrap_or_else(|| stage_label(stage)))
}

fn task_page(task: &Value, selected: Option<i64>, body_height: u16) -> usize {
    let position = task["records"].as_array().and_then(|records| records.iter().position(|r| r["id"].as_i64() == selected)).unwrap_or(0);
    let page_size = usize::from(body_height.saturating_sub(2)).max(1);
    position / page_size * page_size
}

fn classification_label(record: &Value) -> &str {
    match record["classification"].as_str() {
        Some("personal") => "개인",
        Some("work") => "업무",
        _ => "미설정",
    }
}

fn queue_row(request: &str, classification: &str, goal: &str, width: usize) -> String {
    if width < 24 {
        return plain(&format!("{request} | {classification} | {goal}"), width);
    }
    let request_width = ((width - 16) / 2).min(48);
    let goal_width = width - request_width - 16;
    let cell = |value: &str, size: usize| {
        let text = plain(value, size);
        format!("{text}{}", " ".repeat(size.saturating_sub(text.width())))
    };
    format!("│ {} │ {} │ {} │", cell(request, request_width), cell(classification, 6), cell(goal, goal_width))
}

fn company_relation(record: &Value) -> String {
    if let Some(parent) = record["parent_queue_id"].as_i64() {
        return format!("하위 · 상위 #{parent} {}", plain(&string(record, "parent_title"), 20));
    }
    company_progress(record, usize::MAX, &Value::Null).unwrap_or_else(|| "상위 · —".into())
}

/// 상위 행 진행률(Q3·D9). 서버 값만 표시한다: denominator 0·percent null은 `—`,
/// complete=false는 원천 하위 목록 미확정 표식일 뿐 percent를 가리지 않는다.
/// 폭이 모자라면 `queue.progress.drop_order` 순서로 덜어 내고, 그래도 넘치면 None.
fn company_progress(record: &Value, width: usize, template: &Value) -> Option<String> {
    if record["parent_queue_id"].as_i64().is_some() || !record["progress"].is_object() { return None; }
    let progress = &record["progress"];
    let denominator = progress["denominator"].as_u64().unwrap_or(0);
    let Some(percent) = progress["percent"].as_f64().filter(|_| denominator > 0) else {
        return ("상위 · —".width() <= width).then(|| "상위 · —".into());
    };
    let mut parts = vec![("ratio", format!("{}/{denominator}", progress["numerator"].as_u64().unwrap_or(0)))];
    parts.push(("percent", format!("{percent:.0}%")));
    if progress["complete"] == false { parts.push(("incomplete", "· 하위 목록 미확정".into())); }
    let default_order = json!(["incomplete", "ratio"]);
    let order = template["progress"]["drop_order"].as_array().unwrap_or_else(|| default_order.as_array().unwrap());
    let compose = |parts: &[(&str, String)]| format!("상위 · {}", parts.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join(" "));
    let mut text = compose(&parts);
    for key in order.iter().filter_map(Value::as_str) {
        if text.width() <= width { break; }
        parts.retain(|(name, _)| *name != key);
        text = compose(&parts);
    }
    (text.width() <= width).then_some(text)
}

fn company_priority(record: &Value) -> &str {
    record["importance_label"].as_str().unwrap_or("")
}

fn company_table_row(cells: [&str; 5], width: usize, template: &Value, classification_value: &str) -> String {
    let cell = |value: &str, size: usize| {
        let text = plain(value, size);
        format!("{text}{}", " ".repeat(size.saturating_sub(text.width())))
    };
    let state = template["columns"]["state"].as_u64().unwrap_or(9) as usize;
    let importance = template["columns"]["importance"].as_u64().unwrap_or(6) as usize;
    let parent = template["columns"]["parent"].as_u64().unwrap_or(24) as usize;
    let classification = template["columns"]["classification"].as_u64().unwrap_or(6) as usize;
    let fixed = state + importance + parent + classification + 19;
    if template["columns"]["context"] == false || width < fixed + 25 {
        let title_width = (width.saturating_sub(state + classification + 13) / 2).min(template["columns"]["title_max"].as_u64().unwrap_or(42) as usize);
        let flow_width = width.saturating_sub(state + classification + 13 + title_width);
        return plain(&format!("│ {} │ {} │ {} │ {} │", cell(cells[0], title_width), cell(cells[1], state), cell(classification_value, classification), cell(cells[4], flow_width)), width);
    }
    let title_width = ((width - fixed) / 2).min(template["columns"]["title_max"].as_u64().unwrap_or(42) as usize);
    let flow_width = width - fixed - title_width;
    format!("│ {} │ {} │ {} │ {} │ {} │ {} │", cell(cells[0], title_width), cell(cells[1], state), cell(classification_value, classification), cell(cells[2], importance), cell(cells[3], parent), cell(cells[4], flow_width))
}

fn company_queue_row(record: &Value, width: usize, template: &Value, parent_outside_page: bool) -> String {
    // D8(2026-12-09 개정): 서버 트리 배열을 그대로 쓴다. 하위 행은 display_depth만큼 들여 쓰고(단계당 2칸,
    // 최대 4단계) `↳`를 붙인다. display_depth가 없는 기존 서버는 parent_queue_id가 있으면 1단계로 본다.
    let depth = match record["display_depth"].as_u64() {
        Some(depth) => depth as usize,
        None => usize::from(record["parent_queue_id"].as_i64().is_some()),
    };
    let branch = if depth > 0 { format!("{}↳ ", "  ".repeat(depth.min(4) - 1)) } else { String::new() };
    let mark = if record["manual_priority"] == "first" {
        format!("{} ", template["progress"]["manual_priority_mark"].as_str().unwrap_or("↑"))
    } else { String::new() };
    let context = if record["display_parent_hidden"] == true {
        record["ancestor_context"].as_array().and_then(|ancestors| ancestors.last())
            .and_then(|ancestor| ancestor["id"].as_i64()).map(|id| format!(" [조상 #{id}]"))
    } else if parent_outside_page {
        record["display_parent_queue_id"].as_i64().or_else(|| record["parent_queue_id"].as_i64()).map(|id| format!(" [상위 #{id}]"))
    } else { None };
    let classification = template["columns"]["classification"].as_u64().unwrap_or(6) as usize;
    let fixed = ["state","importance","parent"].iter().map(|key| template["columns"][key].as_u64().unwrap_or(0) as usize).sum::<usize>() + classification + 19;
    let compact = template["columns"]["context"] == false || width < fixed + 25;
    let title_max = template["columns"]["title_max"].as_u64().unwrap_or(42) as usize;
    let (title_width, flow_width) = if compact {
        let state = template["columns"]["state"].as_u64().unwrap_or(9) as usize;
        let title_width = (width.saturating_sub(state + classification + 13) / 2).min(title_max);
        (title_width, width.saturating_sub(state + classification + 13 + title_width))
    } else {
        let title_width = ((width - fixed) / 2).min(title_max);
        (title_width, width - fixed - title_width)
    };
    let head = format!("{branch}{mark}#{}{}", record["id"], context.unwrap_or_default());
    // 직접 부모 열이 없는 배치에서는 하위가 있는 상위 행만 제목 칸에 진행률을 붙인다(제목 8칸 이상 보존).
    let progress = (compact && record["progress"]["denominator"].as_u64().is_some_and(|count| count > 0))
        .then(|| company_progress(record, title_width.saturating_sub(head.width() + 4 + 8), template)).flatten()
        .map(|text| format!(" [{text}]")).unwrap_or_default();
    let title = format!("{head}{progress} {}", string(record, "text"));
    let state = record["business_status_label"].as_str().unwrap_or("—");
    let parent_width = template["columns"]["parent"].as_u64().unwrap_or(24) as usize;
    let parent = record["parent_queue_id"].as_i64().map(|id| format!("#{id} {}", string(record, "parent_title")))
        .or_else(|| record["progress"]["denominator"].as_u64().is_some_and(|count| count > 0)
            .then(|| company_progress(record, parent_width, template)).flatten())
        .unwrap_or_else(|| "—".into());
    let current = record["business_current_stage"]["id"].as_str()
        .or_else(|| record["workflow_flow"].as_array()?.iter().find(|stage| stage["state"] == "current")?["id"].as_str());
    let labels = record["workflow_flow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["id"].as_str()?.to_owned(), s["label"].clone())))
        .collect::<serde_json::Map<String, Value>>();
    let diagram = json!({"stage_definition":"observed", "stage":current, "stages":record["workflow_flow"], "display_stage_labels": labels});
    let flow = if record["workflow_flow"].as_array().is_some_and(|stages| !stages.is_empty()) {
        list_stage_diagram(&diagram, flow_width)
    } else { "—".into() };
    company_table_row([&title, state, company_priority(record), &parent, &flow], width, template, classification_label(record))
}

fn colored_stage_cells(row: &str, template: &Value) -> String {
    Regex::new(r"\[([✓●▶◇Ⅱ!—○?]) [^\]]*\]").unwrap().replace_all(row, |capture: &regex::Captures<'_>| {
        let key = match &capture[1] {
            "✓" => "completed", "●" | "▶" => "current", "◇" | "Ⅱ" => "pending", "!" => "failed", _ => "neutral",
        };
        let color = template["colors"][key].as_str().unwrap_or("0");
        format!("\x1b[{color}m{}\x1b[39;22m", &capture[0])
    }).into_owned()
}

fn colored_business_state(row: &str, status: &str, template: &Value) -> String {
    let key = match status {
        "in_progress" => "current",
        "confirmation_wait" | "condition_wait" | "on_hold" => "pending",
        "done" => "completed",
        "queued" | "cancelled" => "neutral",
        _ => return row.to_owned(),
    };
    let mut borders = row.match_indices('│');
    let Some((start, _)) = borders.nth(1) else { return row.to_owned(); };
    let Some((end, _)) = borders.next() else { return row.to_owned(); };
    let start = start + '│'.len_utf8();
    let color = template["colors"][key].as_str().unwrap_or("0");
    format!("{}\x1b[{color}m{}\x1b[39;22m{}", &row[..start], &row[start..end], &row[end..])
}

fn company_queue_page(task: &Value, width: usize, height: usize, selected: Option<i64>, template: &Value) -> Vec<(i64, String)> {
    let records = task["records"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let limit = height.min(template["max_rows"].as_u64().unwrap_or(6) as usize);
    if limit == 0 { return Vec::new(); }
    let position = records.iter().position(|record| record["id"].as_i64() == selected).unwrap_or(0);
    let first = position / limit * limit;
    let page = &records[first..records.len().min(first + limit)];
    page.iter().map(|record| {
        let parent_outside_page = record["display_parent_queue_id"].as_i64()
            .or_else(|| record.get("display_parent_queue_id").is_none().then(|| record["parent_queue_id"].as_i64()).flatten())
            .is_some_and(|parent| !page.iter().any(|row| row["id"].as_i64() == Some(parent)));
        (record["id"].as_i64().unwrap_or(0), company_queue_row(record, width, template, parent_outside_page))
    }).collect()
}

#[cfg(test)]
mod queue_display_tests {
    use super::*;

    #[test]
    fn parent_change_discards_pending_public_snapshot_and_recovers() -> Result<()> {
        let mut refresh = QueueRefresh::new();
        let mut scope = Some(json!({"parent_session":null}));
        let mut task = json!({"state":"observed","records":[{"id":1}]});
        for next in [Some(json!({"parent_session":"A"})), Some(json!({"parent_session":"B"})),
                     None, Some(json!({"parent_session":"B"}))] {
            let (late, receive) = mpsc::channel();
            refresh.pending = Some(receive);
            refresh.default_definition = json!({"old":true});
            assert!(refresh.rebind(&mut scope, next, &mut task));
            assert!(late.send(json!({"state":"observed","read_only":true,"binding":null})).is_err());
            assert!(refresh.default_definition.is_null() && task["records"].is_null());
            if scope.is_none() { continue; }
            let (send, receive) = mpsc::channel();
            send.send(json!({"state":"observed","view":"unified","read_only":true,
                "records":[],"total":0,"queued_count":0}))?;
            refresh.pending = Some(receive);
            refresh.next = Instant::now() + Duration::from_secs(60);
            assert!(refresh.poll(scope.as_mut(), &test_view(), &mut task));
            assert_eq!(task["total"], 0);
        }
        for (snapshot, label) in [(task, "0건"), (json!({"state":"failed"}), "조회 실패"),
                (json!({"state":"unconnected"}), "부모 미연결"),
                (json!({"state":"failed","error_type":"PermissionError"}), "권한 거부")] {
            let mut rows = vec![Vec::new(); 2];
            task_list(&mut rows, 180, 2, &snapshot, None, &test_view())?;
            let heading = String::from_utf8(rows.remove(0))?;
            assert!(heading.contains(label) && !heading.contains("null"));
            assert_eq!(heading.contains("건"), snapshot["state"] == "observed");
        }
        Ok(())
    }

    #[test]
    fn runtime_template_files_reload_and_reject_invalid_config_without_mutating_data() -> Result<()> {
        let path = env::temp_dir().join(format!("vibe-view-template-{}-{}.json", std::process::id(), now().to_bits()));
        let mut style = test_view();
        fs::write(&path, style.to_string())?;
        let first = display_config(&path, include_str!("../view.json"))?;
        validate_view(&first)?;
        style["queue"]["heading"] = json!("다시 읽은 제목");
        style["queue"]["columns"]["title_max"] = json!(30);
        style["queue"]["colors"]["current"] = json!("35");
        style["queue"]["colors"]["detail"] = json!("36");
        style["queue"]["detail_sections"] = json!(["workflow","identity","current_stage","user_report","connection"]);
        fs::write(&path, style.to_string())?;
        let loaded = display_config(&path, include_str!("../view.json"))?;
        validate_view(&loaded)?;
        assert_eq!(loaded["queue"]["heading"], "다시 읽은 제목");
        assert_eq!(first["queue"]["heading"], "작업 큐");
        let record = json!({"id":4,"text":"긴 한글 제목".repeat(30),"business_status_label":"진행 중",
            "parent_queue_id":1,"parent_title":"직접 부모","workflow_flow":[{"id":"request_review","label":"사용자 검토","state":"current"}],
            "business_workflow":{"definition_id":"common-workflow","version":3},"business_current_stage":{"id":"request_review","label":"사용자 검토"}});
        let task = json!({"state":"observed","view":"company","company_api":{"api_ready":true},"records":[record.clone()],"total":1});
        let before = task.clone();
        let row = company_queue_row(&record, 169, &loaded["queue"], false);
        assert_eq!(row.split('│').nth(1).unwrap().width(), 32);
        assert_eq!(row.width(), 169);
        assert!(colored_stage_cells(&row, &loaded["queue"]).contains("\x1b[35m[● 사용자 검토]"));
        let mut detail = vec![Vec::new(); 30];
        task_overlay(&mut detail, 169, 30, &task, &mut 0, Some(4), &loaded)?;
        assert!(String::from_utf8(detail[0].clone())?.starts_with("\x1b[36m업무 정의:"));
        assert_eq!(task, before);
        fs::write(&path, "{invalid")?;
        assert!(display_config(&path, include_str!("../view.json")).is_err());
        fs::remove_file(&path)?;
        assert_eq!(display_config(&path, include_str!("../view.json"))?, test_view());
        for (field, value) in [("max_rows",json!(7)),("detail_sections",json!(["unknown"]))] {
            let mut invalid = test_view(); invalid["queue"][field] = value;
            assert!(validate_view(&invalid).is_err());
        }
        let mut invalid = test_view(); invalid["queue"]["colors"]["current"] = json!("\u{1b}[31m");
        assert!(validate_view(&invalid).is_err());
        Ok(())
    }

    #[test]
    fn company_compact_six_rows_and_overflow_page_preserve_cjk_status_parent_and_current() -> Result<()> {
        let records = (1..=7).map(|id| json!({"id":id,"text":format!("한글 업무 {id}"),"business_status_label":"진행 중",
            "parent_queue_id":3,"parent_title":"직접 부모 제목","importance_label":"중요",
            "workflow_flow":[{"id":"intake","label":"접수","state":"neutral"},
                {"id":"request_review","label":"사용자 검토","state":"current"}]})).collect::<Vec<_>>();
        let task = json!({"state":"observed","view":"company","company_api":{"api_ready":true},"records":records,"total":7});
        let mut output = vec![Vec::new(); 8];
        task_list(&mut output, 169, 8, &task, Some(6), &test_view())?;
        for index in 0..6 {
            let row = String::from_utf8(output[index + 2].clone())?;
            assert!(row.contains(&format!("#{} 한글 업무 {}", index + 1, index + 1)));
            assert!(row.contains("진행 중") && !row.contains("직접 부모 제목") && row.contains("[● 사용자 검토]"));
            assert!(company_relation(&task["records"][index]).contains("상위 #3 직접 부모 제목"));
            assert_eq!(plain(&row, usize::MAX).width(), 169);
            let header = company_table_row(["요청번호·제목", "업무 상태", "중요도", "직접 부모", "단계 흐름"], 169, &test_view()["queue"], "분류");
            let borders = |text: &str| text.match_indices('│').map(|(index, _)| text[..index].width()).collect::<Vec<_>>();
            assert_eq!(borders(&plain(&row, usize::MAX)), borders(&header));
            assert!(colored_stage_cells(&row, &test_view()["queue"]).contains("\x1b[1;36m[● 사용자 검토]"));
        }
        let next = company_queue_page(&task, 169, 6, Some(7), &test_view()["queue"]);
        assert_eq!(next.len(), 1); assert_eq!(next[0].0, 7);
        let mut long = task["records"][0].clone(); long["text"] = json!("아주 긴 한글 제목🙂".repeat(50));
        for width in [24, 40, 80, 120, 169] {
            let row = company_queue_row(&long, width, &test_view()["queue"], false);
            assert!(!row.contains('\n') && row.width() <= width);
            if width >= 80 { assert!(row.contains("진행 중") && !row.contains("직접 부모 제목") && row.contains('●')); }
        }
        assert_eq!(test_view()["queue"]["max_rows"].as_u64().unwrap() + 4, 2 + 6 + 2);
        let original = json!({"stage_definition":"observed","stage":"plan","stages":[
            {"id":"intake","state":"completed"},{"id":"requirements","state":"completed"},
            {"id":"plan","state":"current"},{"id":"implement","state":"recorded"},
            {"id":"verify","state":"blocked"},{"id":"report","state":"failed"},
            {"id":"publish","state":"not_applicable"},{"id":"deploy","state":"waiting"},
            {"id":"requester_confirm","state":"neutral"}]});
        let diagram = stage_diagram(&original, true);
        assert!(diagram.starts_with("[✓ 접수] → [✓ 요구] → [● 계획]"));
        for mark in ["◇", "Ⅱ", "!", "—", "○", "?"] { assert!(diagram.contains(mark)); }
        assert!(list_stage_diagram(&original, 25).starts_with("[● 계획] · "));
        let ansi = colored_stage_cells(&diagram, &test_view()["queue"]);
        let mut frame = ViewFrame::default();
        let mut stdout = Vec::new();
        frame.paint(&mut stdout, 169, vec![ansi.as_bytes().to_vec()])?;
        let stdout = String::from_utf8(stdout)?;
        for sequence in ["\x1b[32m[✓ 접수]", "\x1b[1;36m[● 계획]", "\x1b[1;31m[! 보고]"] {
            assert!(stdout.contains(sequence));
        }
        println!("ORIGINAL_STAGE_ANSI_FRAME={ansi}");
        Ok(())
    }

    #[test]
    fn adapter_snapshot_preserves_company_view_titles_and_legacy_default() {
        let titles = [(2, "[온보딩] DB 설계 및 모델링"), (1, "통합몰 업체 이관 · 레거시 동기화"),
            (3, "통합몰 마이그레이션"), (4, "입점신청 API 개발")];
        let stages = [("intake", "접수"), ("requirements", "요구 확인"), ("plan", "계획"),
            ("test_design", "테스트 설계"), ("implement", "구현"), ("local_verify", "검증"),
            ("report", "보고"), ("deploy", "배포"), ("requester_confirm", "확인")];
        let records = titles.iter().map(|(id, title)| {
            let current = if *id == 1 || *id == 3 { "implement" } else { "local_verify" };
            let flow = stages.iter().map(|(stage, label)| json!({"id":stage,"label":label,
                "state":if *stage == current { "current" } else { "neutral" }})).collect::<Vec<_>>();
            json!({"id":id,"text":title,"business_status_label":"진행 중",
                "business_workflow":{"definition_id":"common-workflow","version":4,"schema_version":2},
                "business_current_stage":{"id":current},"workflow_flow":flow,"execution_status":"queued","phase":null})
        }).collect::<Vec<_>>();
        let company = json!({"state":"observed","view":"company","records":records});
        let snapshot = queue_display_snapshot(&company.to_string());
        assert_eq!(snapshot["view"], "company");
        assert_eq!(snapshot, company);
        for (record, (id, title)) in snapshot["records"].as_array().unwrap().iter().zip(titles) {
            assert_eq!((record["id"].as_i64().unwrap(), record["text"].as_str().unwrap()), (id, title));
            assert!(company_queue_row(record, 240, &test_view()["queue"], false).contains(&format!("#{id}")));
            let (current, label, position) = if id == 1 || id == 3 { ("implement", "구현", 4) } else { ("local_verify", "검증", 5) };
            let flow = record["workflow_flow"].as_array().unwrap();
            assert_eq!(flow.len(), 9);
            assert_eq!(flow.iter().position(|stage| stage["state"] == "current"), Some(position));
            assert_eq!(record["business_current_stage"]["id"], current);
            assert!(flow[..position].iter().all(|stage| stage["state"] == "neutral"));
            for width in [80, 169] {
                let row = company_queue_row(record, width, &test_view()["queue"], false);
                assert!(row.contains(&format!("[● {label}]")) && !row.contains('\n'));
                assert!(row.width() <= width && !row.contains("로컬 검증"));
                let ansi = colored_stage_cells(&row, &test_view()["queue"]);
                assert!(ansi.contains(&format!("\x1b[1;36m[● {label}]")));
            }
            let row = company_queue_row(record, 600, &test_view()["queue"], false);
            assert!(row.contains("[? 접수] → [? 요구 확인] → [? 계획] → [? 테스트 설계]"));
        }
        let page = company_queue_page(&snapshot, 169, 4, None, &test_view()["queue"]);
        assert_eq!(page.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![2, 1, 3, 4]);
        assert_eq!(queue_display_snapshot(r#"{"state":"observed","records":[]}"#),
            json!({"state":"observed","view":"queue","records":[]}));
        for invalid in ["", "invalid JSON", "null", "[]", "42"] {
            assert_eq!(queue_display_snapshot(invalid), json!({"state":"failed","view":"queue"}));
        }
    }

    #[test]
    fn hierarchy_pages_preserve_api_order_ids_ancestor_context_and_stage_colors() -> Result<()> {
        // SCN-COMPANY-HIERARCHY-02: API 순서와 ID를 유지하고 페이지 경계의 부모 문맥만 표시한다.
        let records = [(2, 0, None), (3, 0, None), (1, 1, Some(3)), (4, 2, Some(1)),
                       (10, 0, None), (11, 1, Some(10)), (12, 2, Some(11)), (13, 2, Some(11))]
            .into_iter().map(|(id, depth, parent)| json!({"id":id,"text":format!("한글 업무 {id}"),
                "business_status_label":"진행 중","display_depth":depth,"display_parent_queue_id":parent,
                "parent_queue_id":parent,"display_parent_hidden":false,
                "workflow_flow":[{"id":"intake","label":"접수","state":"completed"},
                    {"id":"implement","label":"구현","state":"neutral"},
                    {"id":"local_verify","label":"검증","state":"current"}]})).collect::<Vec<_>>();
        let task = json!({"state":"observed","view":"company","records":records,"total":8});
        let before = task.clone();
        let style = test_view();
        let page = company_queue_page(&task, 169, 20, Some(4), &style["queue"]);
        assert_eq!(page.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![2, 3, 1, 4, 10, 11]);
        assert!(page[0].1.contains("│ #2 ") && page[1].1.contains("│ #3 "));
        // D8 개정: 깊이만큼 들여 쓴다(단계당 2칸).
        assert!(page[2].1.contains("│ ↳ #1 ") && page[3].1.contains("│   ↳ #4 "));
        assert!(page.iter().all(|(_, row)| !row.contains("[상위")));
        for id in [2, 3, 1, 4, 10, 11, 12, 13] {
            let mut selected = Some(id);
            assert!(!refresh_selection(&task, false, &mut selected));
            assert_eq!(selected, Some(id));
            let mut output = vec![Vec::new(); 8];
            task_list(&mut output, 169, 8, &task, selected, &style)?;
            let visible = company_queue_page(&task, 169, 6, selected, &style["queue"]);
            for (index, (row_id, row)) in visible.iter().enumerate() {
                let rendered = String::from_utf8(output[index + 2].clone())?;
                assert!(plain(&rendered, usize::MAX).contains(row));
                assert_eq!(rendered.starts_with("\x1b[7m"), *row_id == id);
            }
        }
        let next = company_queue_page(&task, 169, 6, Some(12), &style["queue"]);
        assert_eq!(next.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![12, 13]);
        assert!(next.iter().all(|(_, row)| row.contains("[상위 #11]")));
        let mut hidden = task["records"][3].clone();
        hidden["display_depth"] = json!(0);
        hidden["display_parent_queue_id"] = Value::Null;
        hidden["display_parent_hidden"] = json!(true);
        hidden["ancestor_context"] = json!([{"id":3,"title":"뿌리","visible":true},
            {"id":1,"title":"숨긴 직계 부모","visible":false}]);
        let row = company_queue_row(&hidden, 169, &style["queue"], false);
        assert!(row.contains("│ #4 [조상 #1]") && !row.contains('↳') && !row.contains("[상위 #3]"));
        assert_eq!(hidden["parent_queue_id"], 1);
        hidden["display_depth"] = json!(99);
        hidden["text"] = json!("아주 긴 한글 제목🙂".repeat(30));
        // 들여쓰기는 최대 4단계(6칸 + ↳)로 자른다.
        assert!(company_queue_row(&hidden, 169, &style["queue"], false).contains("│       ↳ #4 [조상 #1]"));
        for width in [0, 1, 24, 40, 80, 169] {
            let row = company_queue_row(&hidden, width, &style["queue"], false);
            assert!(row.width() <= width && !row.contains('\n'));
        }
        let wide = company_queue_row(&hidden, 600, &style["queue"], false);
        let ansi = colored_stage_cells(&wide, &style["queue"]);
        for expected in ["\x1b[32m[✓ 접수]", "\x1b[90m[? 구현]", "\x1b[1;36m[● 검증]"] {
            assert!(ansi.contains(expected));
        }
        assert_eq!(task, before);
        Ok(())
    }

    #[test]
    fn deployment_confirmation_stays_visible_in_narrow_queue() {
        let record = json!({"stage_definition":"observed","stage":"requester_confirm","stages":[
            {"id":"local_verify","state":"completed"},
            {"id":"deploy_prepare","state":"completed"},
            {"id":"deploy","state":"completed"},
            {"id":"request_review","state":"completed"},
            {"id":"requester_confirm","state":"blocked"}
        ]});
        assert!(list_stage_diagram(&record, 18).starts_with("[Ⅱ 요청자 확인]"));
        assert!(stage_diagram(&record, false).contains("[✓ 배포 완료]"));
        assert!(stage_diagram(&record, false).contains("[Ⅱ 요청자 확인 대기]"));
    }

    #[test]
    fn scn_32_03_explicit_classification_and_long_rows_fit_terminal_cells() {
        for (value, expected) in [(json!("personal"), "개인"), (json!("work"), "업무"), (Value::Null, "미설정")] {
            let record = json!({"classification":value});
            assert_eq!(classification_label(&record), expected);
            for width in [0, 1, 23, 24, 32, 63, 64, 80, 120, 240] {
                let line = queue_row("#123 요청 원문", expected, &"긴 목표🙂 ".repeat(100), width);
                assert!(line.width() <= width, "width={width}: {line}");
                if width >= 24 {
                    assert!(line.contains(expected));
                    assert!(line.contains('…'));
                }
            }
        }
        assert_eq!(classification_label(&json!({"text":"개인 업무"})), "미설정");
    }

    #[test]
    fn scn_32_04_paging_selection_and_read_only_permissions_remain_separate() -> Result<()> {
        let task = json!({"state":"observed","read_only":true,"total":3,"records":[
            {"id":9,"text":"첫 요청","classification":"personal","goal":"별도 목표"},
            {"id":7,"text":"둘째 요청","classification":"work","goal":"다른 목표"},
            {"id":5,"text":"셋째 요청","goal":"이전 API"}
        ]});
        let mut output = vec![Vec::new(); 4];
        task_list(&mut output, 80, 4, &task, Some(7), &test_view())?;
        let header = String::from_utf8(output[1].clone())?;
        assert!(header.contains("요청") && header.contains("분류") && header.contains("작업 목표"));
        let first = String::from_utf8(output[2].clone())?;
        let selected = String::from_utf8(output[3].clone())?;
        assert!(first.contains("#9 첫 요청"));
        assert!(first.contains("개인") && first.contains("별도 목표"));
        assert!(selected.starts_with("\x1b[7m") && selected.contains("#7 둘째 요청"));
        assert_eq!(task_page(&task, Some(5), 4), 2);
        assert!(!selection_owned(&task, Some(7)));
        assert!(completed_selection(&task, Some(7)).is_none());
        Ok(())
    }

    #[test]
    fn company_flat_rows_keep_status_parent_and_api_progress_within_width() {
        let parent = json!({"id":20,"text":"상위 제목","business_status_label":"대기",
            "urgent":null,"important":true,"importance_label":"중요","parent_queue_id":null,
            "progress":{"numerator":2,"denominator":3,"percent":66.7}});
        assert_eq!(company_priority(&parent), "중요");
        assert_eq!(company_relation(&parent), "상위 · 2/3 67%");
        let empty = json!({"progress":{"numerator":0,"denominator":0,"percent":null}});
        assert_eq!(company_relation(&empty), "상위 · —");
        assert_eq!(company_relation(&json!({"progress":{"numerator":0,"denominator":2,"percent":null,"complete":false}})), "상위 · —");
        let mut child = json!({"id":4,"text":"하위 제목","parent_queue_id":20,
            "parent_title":"긴 상위 제목🙂".repeat(30),"urgent":true,"important":false});
        for label in ["대기", "진행 중", "확인 대기", "조건 대기", "보류", "완료", "취소"] {
            child["business_status_label"] = json!(label);
            assert!(company_relation(&child).starts_with("하위 · 상위 #20 "));
            assert!(company_queue_row(&child, 240, &test_view()["queue"], false).contains(label));
            for width in [0, 1, 23, 24, 40, 80, 240] {
                assert!(company_queue_row(&child, width, &test_view()["queue"], false).width() <= width);
            }
        }
        child["text"] = json!("긴 작업 제목 ".repeat(100));
        for width in [40, 80, 120] {
            let row = company_queue_row(&child, width, &test_view()["queue"], false);
            assert!(row.width() <= width && row.contains("취소"));
            assert!(row.find("#4").unwrap() < row.find("취소").unwrap());
            if width >= 80 { assert!(!company_queue_row(&child, width, &test_view()["queue"], false).contains("#20")); }
        }
    }

    #[test]
    fn parent_progress_follows_new_contract_and_view_drop_order() -> Result<()> {
        // Q3·D9: 서버 progress 원값만 표시하고 좁으면 view.json drop_order로 덜어 낸다.
        let style = test_view();
        let mut parent = json!({"id":20,"text":"상위 업무","business_status_label":"진행 중","parent_queue_id":null,
            "progress":{"numerator":2,"denominator":5,"percent":40,"complete":true}});
        assert_eq!(company_relation(&parent), "상위 · 2/5 40%");
        assert!(company_queue_row(&parent, 169, &style["queue"], false).contains("│ #20 [상위 · 2/5 40%] 상위 업무"));
        parent["progress"]["complete"] = json!(false);
        assert_eq!(company_relation(&parent), "상위 · 2/5 40% · 하위 목록 미확정");
        assert!(company_queue_row(&parent, 169, &style["queue"], false).contains("│ #20 [상위 · 2/5 40%] 상위 업무"));
        assert!(company_queue_row(&parent, 80, &style["queue"], false).contains("│ #20 [상위 · 40%] "));
        let narrow = company_queue_row(&parent, 60, &style["queue"], false);
        assert!(narrow.contains("│ #20 상위") && !narrow.contains("[상위"));
        for width in [0, 1, 24, 40, 60, 80, 169] {
            assert!(company_queue_row(&parent, width, &style["queue"], false).width() <= width);
        }
        let mut wide = style["queue"].clone();
        wide["columns"]["context"] = json!(true);
        let row = company_queue_row(&parent, 240, &wide, false);
        assert_eq!(row.split('│').nth(5).unwrap().trim(), "상위 · 2/5 40%");
        assert!(!row.split('│').nth(1).unwrap().contains("[상위"));
        wide["columns"]["parent"] = json!(40);
        assert_eq!(company_queue_row(&parent, 240, &wide, false).split('│').nth(5).unwrap().trim(), "상위 · 2/5 40% · 하위 목록 미확정");
        wide["columns"]["parent"] = json!(24);
        wide["progress"]["drop_order"] = json!(["ratio"]);
        assert_eq!(company_queue_row(&parent, 240, &wide, false).split('│').nth(5).unwrap().trim(), "—");
        parent["progress"] = json!({"numerator":0,"denominator":3,"percent":null,"complete":false});
        assert!(company_queue_row(&parent, 169, &style["queue"], false).contains("#20 [상위 · —] "));
        parent["progress"] = json!({"numerator":0,"denominator":0,"percent":null,"complete":true});
        assert!(!company_queue_row(&parent, 169, &style["queue"], false).contains("[상위"));
        assert_eq!(company_relation(&parent), "상위 · —");
        let mut invalid = test_view();
        invalid["queue"]["progress"]["drop_order"] = json!(["title"]);
        assert!(validate_view(&invalid).is_err());
        validate_view(&test_view())?;
        Ok(())
    }

    #[test]
    fn flat_server_order_marks_children_once_and_manual_priority_without_reordering() -> Result<()> {
        // D8: 서버 평면 목록을 재정렬하지 않고 하위는 `↳`·직접 부모로만, manual_priority는 표식만.
        let records = json!([
            {"id":30,"text":"사용자 지정","business_status_label":"대기","manual_priority":"first"},
            {"id":4,"text":"하위 A","business_status_label":"진행 중","parent_queue_id":20,"parent_title":"상위"},
            {"id":20,"text":"상위","business_status_label":"진행 중",
                "progress":{"numerator":1,"denominator":2,"percent":50,"complete":true}},
            {"id":5,"text":"하위 B","business_status_label":"대기","parent_queue_id":20,"parent_title":"상위"}]);
        let task = json!({"state":"observed","view":"unified","read_only":true,"queue_api":{"api_ready":true},"total":4,"records":records});
        let style = test_view();
        let page = company_queue_page(&task, 169, 6, None, &style["queue"]);
        assert_eq!(page.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![30, 4, 20, 5]);
        assert!(page[0].1.contains("│ ↑ #30 사용자 지정"));
        assert!(page[1].1.contains("│ ↳ #4 하위 A") && page[3].1.contains("│ ↳ #5 하위 B"));
        assert!(page[2].1.contains("│ #20 [상위 · 1/2 50%] 상위"));
        let next = company_queue_page(&task, 169, 1, Some(5), &style["queue"]);
        assert!(next[0].1.contains("│ ↳ #5 [상위 #20] 하위 B"));
        let mut wide = style["queue"].clone();
        wide["columns"]["context"] = json!(true);
        let row = company_queue_row(&task["records"][1], 240, &wide, false);
        assert_eq!(row.split('│').nth(5).unwrap().trim(), "#20 상위");
        Ok(())
    }

    #[test]
    fn names_summary_uses_notification_row_only_when_space_remains() {
        assert_eq!(names_notice_width("", 200), None);
        let summary = "이름 불일치 2 · exec 분할 1";
        let needed = summary.width() + 3;
        assert_eq!(names_notice_width(summary, needed + 19), None);
        assert_eq!(names_notice_width(summary, needed + 20), Some(20));
        assert_eq!(names_notice_width(summary, 200), Some(200 - needed));
        assert_eq!(test_view()["queue"]["max_rows"], 6);
    }

    #[test]
    fn unified_empty_failed_and_stale_last_good_remain_distinct() -> Result<()> {
        // SCN-ALL-REFRESH-01: 빈 성공·취득 실패·마지막 정상 목록을 유지한 갱신 실패를 구별한다.
        let style = test_view();
        let mut task = json!({"state":"observed","view":"unified","read_only":true,"binding":null,
            "queue_api":{"api_ready":true},"observed_at":"2026-12-01T15:00:00+09:00",
            "records":[{"id":6,"text":"마지막 정상 요청","classification":null}],"total":1});
        let records = task["records"].clone();
        let mut empty = task.clone();
        empty["records"] = json!([]); empty["total"] = json!(0);
        let mut output = vec![Vec::new(); 4];
        task_list(&mut output, 240, 4, &empty, None, &style)?;
        assert!(String::from_utf8(output[1].clone())?.contains("표시할 큐 없음"));
        assert!(!String::from_utf8(output[0].clone())?.contains("조회 미확인"));
        let mut refresh = QueueRefresh::new();
        refresh.next = Instant::now() + Duration::from_secs(60);
        let (send, receive) = mpsc::channel();
        send.send(json!({"state":"transient_failure","view":"unified","read_only":true,"binding":null}))?;
        refresh.pending = Some(receive);
        let mut scope = json!({"binding":["existing-parent"]});
        assert!(refresh.poll(Some(&mut scope), &style, &mut task));
        assert_eq!(task["state"], "observed");
        assert_eq!(task["stale"], true);
        assert_eq!(task["records"], records);
        assert_eq!(scope["binding"], json!(["existing-parent"]));
        let mut output = vec![Vec::new(); 4];
        task_list(&mut output, 240, 4, &task, Some(6), &style)?;
        assert!(String::from_utf8(output[0].clone())?.contains("갱신 실패"));
        assert!(String::from_utf8(output[2].clone())?.contains("#6 마지막 정상 요청"));
        let (send, receive) = mpsc::channel::<Value>();
        drop(send);
        refresh.pending = Some(receive);
        assert!(refresh.poll(Some(&mut scope), &style, &mut task));
        assert_eq!(task, json!({"state":"failed","view":"unified","read_only":true}));
        let mut output = vec![Vec::new(); 4];
        task_list(&mut output, 240, 4, &task, None, &style)?;
        let heading = String::from_utf8(output[0].clone())?;
        let message = String::from_utf8(output[1].clone())?;
        assert!(heading.contains("작업 큐 · 조회 미확인"));
        assert!(message.contains("미확인") && !message.contains("표시할 큐 없음"));
        Ok(())
    }

    #[test]
    fn unified_mixed_rows_preserve_classification_optional_metadata_order_and_selection() -> Result<()> {
        // SCN-ALL-RENDER-01: 내부 정규화 입력만 사용해 전체 큐 혼합 행을 검증한다.
        let records = [(20, "work", 0, None), (3, "personal", 0, None), (1, "", 1, Some(3)),
                       (4, "work", 2, Some(1)), (9, "personal", 0, None), (8, "", 0, None),
                       (7, "work", 1, Some(8))].into_iter().map(|(id, classification, depth, parent)| {
            json!({"id":id,"text":format!("한글 제목 {id}"),
                "classification":if classification.is_empty() { Value::Null } else { json!(classification) },
                "display_depth":depth,"display_parent_queue_id":parent,"parent_queue_id":parent,
                "execution_status":"running","phase":"implement","owner_tool":"codex","owner_thread":"original"})
        }).collect::<Vec<_>>();
        let mut task = json!({"state":"observed","view":"unified","read_only":true,
            "queue_api":{"api_ready":true},"total":7,"records":records});
        task["records"][1]["business_status"] = json!("in_progress");
        task["records"][1]["business_status_label"] = json!("진행 중");
        task["records"][1]["workflow_flow"] = json!([
            {"id":"intake","label":"접수","state":"completed"},
            {"id":"local_verify","label":"검증","state":"current"}]);
        let before = task.clone();
        let style = test_view();
        assert_eq!(style["queue"]["heading"], "작업 큐");
        assert_eq!(style["queue"]["columns"]["classification"], 6);
        let page = company_queue_page(&task, 240, 6, Some(1), &style["queue"]);
        assert_eq!(page.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![20, 3, 1, 4, 9, 8]);
        for ((_, row), expected) in page.iter().zip(["업무", "개인", "미설정", "업무", "개인", "미설정"]) {
            assert_eq!(row.split('│').nth(3).unwrap().trim(), expected);
            assert_eq!(row.split('│').nth(3).unwrap().width(), 8);
        }
        assert!(page[2].1.contains("│ ↳ #1 ") && page[3].1.contains("│   ↳ #4 "));
        let general = &page[0].1;
        assert_eq!(general.split('│').nth(2).unwrap().trim(), "—");
        assert_eq!(general.split('│').nth(4).unwrap().trim(), "—");
        assert!(!general.contains("running") && !general.contains("implement") && !general.contains('●'));
        for selected in [20, 3, 1, 4, 9, 8, 7] {
            let mut output = vec![Vec::new(); 8];
            task_list(&mut output, 240, 8, &task, Some(selected), &style)?;
            assert!(String::from_utf8(output[0].clone())?.contains("작업 큐"));
            assert!(String::from_utf8(output[1].clone())?.contains("분류"));
            let visible = company_queue_page(&task, 240, 6, Some(selected), &style["queue"]);
            for (index, (id, row)) in visible.iter().enumerate() {
                let rendered = String::from_utf8(output[index + 2].clone())?;
                assert_eq!(plain(&rendered, usize::MAX), *row);
                assert_eq!(rendered.starts_with("\x1b[7m"), *id == selected);
                if *id == 3 {
                    assert!(rendered.contains("\x1b[1;36m 진행 중"));
                    assert!(rendered.contains("\x1b[32m[✓ 접수]") && rendered.contains("\x1b[1;36m[● 검증]"));
                }
            }
        }
        let next = company_queue_page(&task, 240, 6, Some(7), &style["queue"]);
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].0, 7);
        assert!(next[0].1.contains("[상위 #8]"));
        let mut six = task.clone();
        six["records"].as_array_mut().unwrap().pop();
        assert_eq!(company_queue_page(&six, 240, 6, Some(8), &style["queue"]), page);
        for width in [0, 1, 24, 40, 80, 169] {
            for record in task["records"].as_array().unwrap() {
                let row = company_queue_row(record, width, &style["queue"], false);
                assert!(row.width() <= width && !row.contains('\n'));
            }
        }
        assert_eq!(task, before);
        Ok(())
    }

    #[test]
    fn business_state_colors_preserve_korean_text_stage_colors_and_selection() -> Result<()> {
        // SCN-COMPANY-COLORS-01: 업무 상태 셀만 기존 팔레트로 칠하고 단계와 선택 강조를 유지한다.
        for (status, label, color) in [
            ("in_progress", "진행 중", "1;36"), ("confirmation_wait", "확인 대기", "33"),
            ("condition_wait", "조건 대기", "33"), ("queued", "대기", "90"),
            ("on_hold", "보류", "33"), ("done", "완료", "32"), ("cancelled", "취소", "90"),
        ] {
            let task = json!({"state":"observed","view":"company","records":[{
                "id":4,"text":format!("제목에도 {label}"),"business_status":status,"business_status_label":label,
                "workflow_flow":[{"id":"intake","label":"접수","state":"completed"},
                    {"id":"local_verify","label":"검증","state":"current"}]}]});
            let style = test_view();
            let original = company_queue_row(&task["records"][0], 240, &style["queue"], false);
            let mut output = vec![Vec::new(); 3];
            task_list(&mut output, 240, 3, &task, Some(4), &style)?;
            let row = String::from_utf8(output[2].clone())?;
            assert_eq!(plain(&row, usize::MAX), original, "status={status}");
            assert!(row.starts_with("\x1b[7m│") && row.ends_with("\x1b[0m"));
            let title_cell = row.split('│').nth(1).unwrap();
            assert!(title_cell.contains(&format!("제목에도 {label}")) && !title_cell.contains('\x1b'));
            let state_cell = row.split('│').nth(2).unwrap();
            assert!(state_cell.starts_with(&format!("\x1b[{color}m")), "status={status}");
            assert!(state_cell.ends_with("\x1b[39;22m"));
            assert_eq!(plain(state_cell, usize::MAX).trim(), label);
            assert!(row.contains("\x1b[32m[✓ 접수]\x1b[39;22m"));
            assert!(row.contains("\x1b[1;36m[● 검증]\x1b[39;22m"));
            assert!(!row[..row.len() - "\x1b[0m".len()].contains("\x1b[0m"));
        }
        Ok(())
    }

    #[test]
    fn company_contract_rendering_preserves_api_order_and_disables_actions() -> Result<()> {
        let mut task = json!({"state":"observed","view":"company","read_only":true,"total":2,
            "company_api":{"api_version":"company-queue/v1","contract_ready":true,"api_ready":false},
            "records":[
                {"id":20,"text":"상위 제목","business_status_label":"대기",
                    "progress":{"numerator":0,"denominator":0,"percent":null}},
                {"id":4,"text":"하위 제목","business_status_label":"확인 대기",
                    "parent_queue_id":20,"parent_title":"상위 제목"}
            ]});
        let mut output = vec![Vec::new(); 4];
        task_list(&mut output, 120, 4, &task, Some(4), &test_view())?;
        assert!(String::from_utf8(output[0].clone())?.contains("API 준비중"));
        let header = String::from_utf8(output[0].clone())?;
        assert!(!header.contains("부모 미연결") && !header.contains("서브") && !header.contains("연결 미확인"));
        assert!(String::from_utf8(output[2].clone())?.contains("#20 상위 제목"));
        let row = String::from_utf8(output[3].clone())?;
        assert!(row.contains("#4 하위 제목") && row.contains("확인 대기"));
        assert!(!row.contains("#20"));
        assert!(row.starts_with("\x1b[7m"));
        assert!(!selection_owned(&task, Some(4)));
        assert!(completed_selection(&task, Some(4)).is_none());
        let mut detail = vec![Vec::new(); 20];
        task_overlay(&mut detail, 160, 20, &task, &mut 0, Some(4), &test_view())?;
        let detail = detail.into_iter().map(String::from_utf8).collect::<std::result::Result<Vec<_>, _>>()?.join("\n");
        assert!(detail.contains("상위 #20 상위 제목"));
        assert!(!detail.contains("스레드:") && !detail.contains("부모 미연결") && !detail.contains("서브 실행 관측"));
        assert!(!detail.contains("현재 설명:") && !detail.contains("사용자 보고 진행"));
        task["records"][1]["user_report"] = json!({"current_description":"구현 진행 설명",
            "next_action":"관련 검증", "user_reported_current_progress":"사용자 원문 진행",
            "latest_result":"성공 · 배포 완료 (판본 2)"});
        task["records"][1]["execution_status"] = json!("queued");
        task["records"][1]["business_status_label"] = json!("진행 중");
        task["records"][1]["parent_link"] = json!({"kind":"user_confirmed_pending", "remote_parent_asserted":false});
        let mut detail = vec![Vec::new(); 30];
        task_overlay(&mut detail, 160, 30, &task, &mut 0, Some(4), &test_view())?;
        let detail = detail.into_iter().map(String::from_utf8).collect::<std::result::Result<Vec<_>, _>>()?.join("\n");
        for expected in ["현재 설명: 구현 진행 설명", "다음 행동: 관련 검증",
            "사용자 보고 진행(API 집계와 별개): 사용자 원문 진행", "업무 상태: 진행 중", "실행 상태: queued", "상위 #20 상위 제목",
            "작업 결과: 성공 · 배포 완료 (판본 2)"] {
            assert!(detail.contains(expected), "missing {expected}");
        }
        assert!(!detail.contains("원격 부모") && !detail.contains("실행 승인"));
        assert!(detail.contains("업무 정의: API 미제공") && detail.contains("업무 현재 단계: API 미제공"));
        task["records"][1]["phase"] = Value::Null;
        task["records"][1]["business_workflow"] = json!({"definition_id":"common-workflow", "version":3,
            "execution_binding":false,"stages":[{"id":"request_review","label":"사용자 검토"}]});
        task["records"][1]["workflow_flow"] = json!([{"id":"request_review","label":"사용자 검토","state":"current"}]);
        task["records"][1]["business_current_stage"] = json!({"id":"request_review","label":"사용자 검토",
            "state":"user_review","reason":"사용자 제공 근거","completion_claim":false});
        let mut detail = vec![Vec::new(); 40];
        task_overlay(&mut detail, 160, 40, &task, &mut 0, Some(4), &test_view())?;
        let detail = detail.into_iter().map(String::from_utf8).collect::<std::result::Result<Vec<_>, _>>()?.join("\n");
        assert!(detail.contains("업무 정의: common-workflow v3 · [▶ 사용자 검토]"));
        assert!(detail.contains("업무 현재 단계: 사용자 검토") && detail.contains("단계 근거: 사용자 제공 근거"));
        assert!(detail.contains("실행 현재 단계: 없음") && !detail.contains("단계 미정의"));
        task["records"][1]["business_current_stage"] = Value::Null;
        task["records"][1]["workflow_flow"][0]["state"] = json!("neutral");
        let mut detail = vec![Vec::new(); 40];
        task_overlay(&mut detail, 160, 40, &task, &mut 0, Some(4), &test_view())?;
        let detail = detail.into_iter().map(String::from_utf8).collect::<std::result::Result<Vec<_>, _>>()?.join("\n");
        assert!(detail.contains("업무 정의: common-workflow v3 · 사용자 검토"));
        assert!(detail.contains("업무 현재 단계: API 미제공") && !detail.contains("단계 미정의"));
        task["records"] = json!([]);
        task["total"] = json!(0);
        task["company_api"]["api_ready"] = json!(true);
        let mut empty = vec![Vec::new(); 4];
        task_list(&mut empty, 120, 4, &task, None, &test_view())?;
        assert!(String::from_utf8(empty[1].clone())?.contains("등록된 회사 큐 없음"));
        assert!(!String::from_utf8(empty[0].clone())?.contains("API 준비중"));
        Ok(())
    }
}

fn task_list(output: &mut [Vec<u8>], width: u16, height: u16, task: &Value, selected: Option<i64>, style: &Value) -> Result<()> {
    if height == 0 { return Ok(()); }
    let columns = usize::from(width);
    let unified = task["view"] == "unified";
    let company = unified || task["view"] == "company";
    let api = if unified { &task["queue_api"] } else { &task["company_api"] };
    let heading = if unified && task["state"] != "observed" { "작업 큐 · 조회 미확인" }
        else if company && api["synthetic"] == true { "작업 큐 · 합성 fixture" }
        else if company && api["api_ready"] != true { "작업 큐 · API 준비중" }
        else if company { style["queue"]["heading"].as_str().unwrap_or("작업 큐") }
        else if task["company_api"].is_object() { "작업 큐 · 회사계약 미연결" }
        else { "작업 큐" };
    let title = if task["state"] != "observed" {
        let reason = match task["state"].as_str() {
            Some("unconnected" | "parent_unbound") => "부모 미연결",
            _ if task["error_type"] == "PermissionError" => "권한 거부",
            _ => "조회 실패",
        };
        format!("작업 큐 · 조회 미확인 · {reason}")
    } else if company {
        format!("{heading}{} · {}건(대기 {}) · 확인 대기 {} · 조회 {} · ↑↓/jk/ㅓㅏ 선택 / Enter 상세",
            if task["stale"] == true { " · 갱신 실패" } else if task["parent_unbound"] == true { " · 조회 전용(부모 미연결)" } else { "" },
            task["total"], task["queued_count"], task["review_count"].as_u64().unwrap_or(0),
            task["observed_at"].as_str().and_then(|at| at.get(11..19)).unwrap_or("미확인"))
    } else { format!("{heading}{} · 확인 대기 {} · {}건(대기 {}) · 조회 {} · {} · 연결 {} · ↑↓/jk/ㅓㅏ 선택 / Enter 상세{}",
        if task["read_only"] == true { " · 조회 전용(부모 미연결)" }
            else if task["stale"] == true { " · 갱신 실패" } else { "" },
        task["review_count"].as_u64().unwrap_or(0), task["total"], task["queued_count"],
        task["observed_at"].as_str().and_then(|at| at.get(11..19)).unwrap_or("미확인"),
        string(task, "subagent_summary"),
        task["thread"].as_str().unwrap_or("미확인").chars().take(8).collect::<String>(),
        if task["limited"] == true { " · 최근12건" } else { "" }) };
    let heading_color = style["queue"]["colors"]["heading"].as_str().unwrap_or("1;36");
    write!(output[0], "\x1b[{heading_color}m{}\x1b[0m", plain(&title, columns))?;
    if task["state"] != "observed" || task["records"].as_array().is_none_or(Vec::is_empty) {
        let empty = if task["state"] == "observed" && company {
                if unified { "표시할 큐 없음 · 완료·취소 이력은 별도 보존" }
                else { "등록된 회사 큐 없음 · 원격 회사 이슈 수를 뜻하지 않음 · 기존 큐는 별도 보존" }
            } else if task["state"] == "observed" { "진행 중·대기·완료 확인 대기 작업 없음 · 확인된 결과는 큐 이력에 보존" }
            else { "연결/작업 기록 미확인 · t 상세에서 확인" };
        if height > 1 { write!(output[1], "{}", plain(empty, columns))?; }
        return Ok(());
    }
    if height > 1 {
        let header = if company {
            let labels = &style["queue"]["columns"]["labels"];
            company_table_row([labels[0].as_str().unwrap_or(""),labels[1].as_str().unwrap_or(""),labels[2].as_str().unwrap_or(""),labels[3].as_str().unwrap_or(""),labels[4].as_str().unwrap_or("")], columns, &style["queue"], "분류")
        }
            else { queue_row("요청", "분류", "작업 목표", columns) };
        write!(output[1], "\x1b[{heading_color}m{header}\x1b[0m")?;
    }
    if company {
        let page = company_queue_page(task, columns, usize::from(height.saturating_sub(2)), selected, &style["queue"]);
        for (index, (id, line)) in page.into_iter().enumerate() {
            if Some(id) == selected && line.starts_with('│') { write!(output[index + 2], "\x1b[{}m", style["queue"]["colors"]["selected"].as_str().unwrap_or("7"))?; }
            let status = task["records"].as_array().and_then(|records| records.iter().find(|record| record["id"].as_i64() == Some(id)))
                .and_then(|record| record["business_status"].as_str()).unwrap_or("");
            let line = colored_business_state(&line, status, &style["queue"]);
            write!(output[index + 2], "{}\x1b[0m", colored_stage_cells(&line, &style["queue"]))?;
        }
        return Ok(());
    }
    let first = task_page(task, selected, height);
    for (index, record) in task["records"].as_array().into_iter().flatten().skip(first).take(usize::from(height.saturating_sub(2))).enumerate() {
        let output = &mut output[index + 2];
        if record["id"].as_i64() == selected { write!(output, "\x1b[7m")?; }
        let row = if company { company_queue_row(record, columns, &style["queue"], false) }
            else { queue_row(&format!("#{} {}", record["id"], string(record, "text")),
                classification_label(record), &string(record, "goal"), columns) };
        write!(output, "{row}\x1b[0m")?;
    }
    Ok(())
}

const COMPLETION_BUTTON: &str = "[c 완료 확인·목록에서 치우기]";

fn completed_selection(task: &Value, selected: Option<i64>) -> Option<&Value> {
    if task["state"] != "observed" || task["stale"] == true || task["read_only"] == true
        || task["binding"].is_null() || task["thread"].as_str().is_none_or(str::is_empty) { return None; }
    task["records"].as_array()?.iter().find(|record| record["id"].as_i64() == selected
        && record["owner_tool"] == "codex" && record["owner_thread"] == task["thread"]
        && record["queue_status"] == "done" && record["completion_confirmed"] != true
        && record["completion_token"].as_str().is_some_and(|v| !v.is_empty()))
}

fn selection_owned(task: &Value, selected: Option<i64>) -> bool {
    if task["stale"] == true || task["read_only"] == true || task["binding"].is_null()
        || task["thread"].as_str().is_none_or(str::is_empty) { return false; }
    task["state"] == "observed" && task["records"].as_array().is_some_and(|records|
        records.iter().any(|record| record["id"].as_i64() == selected
            && record["owner_tool"] == "codex" && record["owner_thread"] == task["thread"]))
}

fn task_overlay(output: &mut [Vec<u8>], width: u16, height: u16, task: &Value, offset: &mut usize, selected: Option<i64>, style: &Value) -> Result<()> {
    let unified = task["view"] == "unified";
    let company = unified || task["view"] == "company";
    let api = if unified { &task["queue_api"] } else { &task["company_api"] };
    let expanded = company || task["expanded"] == true || task["state"] != "observed";
    let mut lines = Vec::new();
    let mut connection_lines = if company {
        vec![format!("{} API: {} · 조회 전용", if unified { "작업 큐" } else { "회사" }, api["api_version"]),
            format!("조회: {} · {}", string(task, "observed_at"), string(task, "reason"))]
    } else { vec![format!("스레드: {}", string(task, "thread")),
        format!("관측: {} · 확인 {} · {} {}", string(task, "state"), string(task, "observed_at"), string(task, "phase"), string(task, "error_type")),
        format!("연결: {}", task["reason"].as_str().unwrap_or(if task["state"] == "observed" {
            "공식 부모 thread/PID/cwd 검증 · public vibe queue" } else { "검증/조회 미완료" })),
        "에이전트·thread·pane은 별개 · 실행/접수/열람은 완료·승인 근거 아님".into()] };
    if task["stale"] == true {
        lines.push(format!("갱신 실패 · 마지막 조회 {}", string(task, "observed_at")));
    }
    if task["state"] != "observed" {
        connection_lines.push("상태 팝업의 대화 연결을 확인하세요".into());
    }
    for record in task["records"].as_array().into_iter().flatten().filter(|record| record["id"].as_i64() == selected) {
        if company {
            let identity = vec![format!("요청 #{}: {}", record["id"], string(record, "text")),
                format!("분류: {}", classification_label(record)),
                format!("업무 상태: {} · {}", record["business_status_label"].as_str().unwrap_or("—"), company_priority(record)),
                company_relation(record),
                format!("실행 상태: {} · 실행 현재 단계: {}", string(record, "execution_status"),
                    record["phase"].as_str().filter(|v| !v.is_empty()).unwrap_or("없음")),
                format!("접수: {} · 수정: {}", string(record, "received_at"), string(record, "updated_at")),
                format!("계약: {} · API 준비: {} · CAS: {}", api["api_version"],
                    api["api_ready"], record["version"]),
                "API 순서·진행률 원값 유지 · 조회 전용 · 실행·완료 확인 불가".into()];
            let mut workflow = Vec::new();
            if record["business_workflow"].is_object() {
                let stages = record["workflow_flow"].as_array().into_iter().flatten().map(|stage| {
                    let label = string(stage, "label");
                    match stage["state"].as_str() {
                        Some("current") => format!("[▶ {label}]"), Some("done") => format!("[완료 {label}]"),
                        Some("failed") => format!("[실패 {label}]"), _ => label,
                    }
                }).collect::<Vec<_>>().join(" → ");
                workflow.push(format!("업무 정의: {} v{} · {stages}",
                    string(&record["business_workflow"], "definition_id"), record["business_workflow"]["version"]));
            } else { workflow.push(if unified { "업무 정의: —" } else { "업무 정의: API 미제공" }.into()); }
            let mut current_stage = Vec::new();
            if let Some(label) = record["business_current_stage"]["label"].as_str().filter(|v| !v.is_empty()) {
                current_stage.push(format!("업무 현재 단계: {label}"));
                if let Some(reason) = record["business_current_stage"]["reason"].as_str().filter(|v| !v.is_empty()) {
                    current_stage.push(format!("단계 근거: {reason}"));
                }
            } else { current_stage.push(if unified { "업무 현재 단계: —" } else { "업무 현재 단계: API 미제공" }.into()); }
            let mut user_report = Vec::new();
            for (key, label) in [("current_description", "현재 설명"), ("next_action", "다음 행동"),
                ("user_reported_current_progress", "사용자 보고 진행(API 집계와 별개)"),
                ("latest_result", "작업 결과")] {
                if let Some(value) = record["user_report"][key].as_str().filter(|v| !v.is_empty()) {
                    user_report.push(format!("{label}: {value}"));
                }
            }
            let mut sections = HashMap::from([("identity", identity), ("workflow", workflow),
                ("current_stage", current_stage), ("user_report", user_report), ("connection", connection_lines.clone())]);
            for section in style["queue"]["detail_sections"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                lines.extend(sections.remove(section).unwrap_or_default());
            }
            continue;
        }
        lines.extend([format!("요청 #{}: {}", record["id"], string(record, "text")),
            format!("분류: {} · 작업 목표: {}", classification_label(record), string(record, "goal")),
            format!("요청 배정: {} / {}", record["owner_tool"].as_str().unwrap_or("미배정"), record["owner_thread"].as_str().unwrap_or("미배정")),
            format!("단계 흐름: {}", stage_diagram(record, false)),
            format!("현재 단계: {} · 큐 상태: {} · 저장 상태: {}", record["stage"].as_str().map(stage_label).unwrap_or("세부단계 미기록"), string(record, "state"), string(record, "queue_status")),
            format!("대기 사유: {}", record["wait"].as_str().filter(|v| !v.is_empty()).unwrap_or("미기록")),
            format!("현재 단계/판본/시도의 실제 결과: {}", record["result"].as_str().filter(|v| !v.is_empty()).unwrap_or("미확인")),
            format!("실행 판본: {} · 시도 {} · 기록 갱신 {}", record["version"], record["attempt"], record["updated_at"].as_str().unwrap_or("미확인")),
            format!("다음 행동(저장된 재개조건/안내): {}", record["next_action"].as_str().filter(|v| !v.is_empty()).unwrap_or("미확인"))]);
        if record["artifacts"].as_array().is_none_or(Vec::is_empty) {
            lines.push("확인 산출물/판본/원문 참조: 미기록 · 열람을 확인으로 추정하지 않음".into());
        }
        for artifact in record["artifacts"].as_array().into_iter().flatten() {
            lines.extend([format!("산출물 {} / {} v{} · 확인 {}", artifact["stage"], artifact["id"], artifact["version"], string(artifact, "decision")),
                format!("원문 참조: {}", artifact["reference"]),
                format!("확인 근거: {}", artifact["confirmation_reference"])]);
        }
    }
    if !company || lines.is_empty() { lines.extend(connection_lines); }
    if task["limited"] == true { lines.push("연결 요청 목록 일부만 표시".into()); }
    if !company {
        if let Some(subagents) = task["subagents"].as_str() { lines.push(format!("별도 서브 실행 관측: {subagents}")); }
    }
    if !expanded {
        if let Some(record) = task["records"].as_array().into_iter().flatten().find(|record| record["id"].as_i64() == selected) {
            let result = record["result"].as_str().filter(|v| !v.is_empty()).unwrap_or("기록된 결과 없음 · v로 근거 확인");
            let brief = result.split_once(". ").map(|(sentence, _)| format!("{sentence}. · v 전체 근거"))
                .unwrap_or_else(|| result.to_owned());
            let next = if record["review_decision"] == "deferred" { "문서 검토 보류 · 검토 후 대화에서 확인/수정 요청" }
                else if record["review_decision"] == "changes_requested" { "수정 요청 보완 후 다시 결과 확인" }
                else if record["queue_status"] == "done" { "결과 확인 후 대화 또는 c로 완료 확인" }
                else { record["next_action"].as_str().filter(|v| !v.is_empty()).unwrap_or("미기록") };
            lines = vec![format!("#{} · 큐 상태 {} · {} · {}{}", record["id"], string(record, "state"),
                    list_stage_diagram(record, usize::from(width) / 3), string(record, "goal"),
                    if task["stale"] == true { " · 갱신 실패" } else { "" }),
                format!("결과: {brief}"),
                format!("배정: {} / {} · {} · 다음: {next}", record["owner_tool"].as_str().unwrap_or("미배정"),
                    record["owner_thread"].as_str().unwrap_or("미배정"),
                    if selection_owned(task, selected) { "연결 대화 일치" } else { "조회 전용" })];
            if record["waiting"] == true {
                lines.insert(1, format!("대기 사유: {} · v 전체 근거", record["wait"].as_str().filter(|v| !v.is_empty()).unwrap_or("미기록")));
            }
        }
    }
    let columns = usize::from(width).max(1);
    let mut wrapped = Vec::new();
    for line in lines {
        if !expanded { wrapped.push(plain(&line, columns.saturating_sub(1))); continue; }
        for line in line.lines() {
            let mut row = String::new();
            let mut used = 0;
            for c in line.chars().filter(|c| !c.is_control()) {
                let size = c.width().unwrap_or(0);
                if used + size > columns && !row.is_empty() { wrapped.push(row); row = String::new(); used = 0; }
                row.push(c); used += size;
            }
            wrapped.push(row);
        }
    }
    let visible = usize::from(height.saturating_sub(1));
    *offset = (*offset).min(wrapped.len().saturating_sub(visible));
    for (index, line) in wrapped.iter().skip(*offset).take(visible).enumerate() {
        let line = plain(line, columns);
        if company {
            write!(output[index], "\x1b[{}m{line}\x1b[0m", style["queue"]["colors"]["detail"].as_str().unwrap_or("0"))?;
        } else { write!(output[index], "{line}")?; }
    }
    if height > 0 {
        let output = &mut output[usize::from(height - 1)];
        if completed_selection(task, selected).is_some() {
            write!(output, "\x1b[32m{}\x1b[0m", plain(&format!("{COMPLETION_BUTTON} · v {} · ↑↓/jk/ㅓㅏ 스크롤 · t/Esc 복귀", if expanded { "요약" } else { "전체 근거" }), columns))?;
        } else {
            write!(output, "{}", plain(&format!("작업 상세 · v {} · ↑↓/jk/ㅓㅏ 스크롤 · s 서브관측 · t/Esc 복귀", if expanded { "요약" } else { "전체 근거" }), columns))?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct ViewFrame {
    width: u16,
    rows: Vec<Vec<u8>>,
}

impl ViewFrame {
    fn paint(&mut self, output: &mut impl Write, width: u16, rows: Vec<Vec<u8>>) -> Result<()> {
        use crossterm::{cursor, queue, terminal};
        let resized = self.width != width || self.rows.len() != rows.len();
        let mut update = Vec::new();
        queue!(update, terminal::BeginSynchronizedUpdate)?;
        let prefix_len = update.len();
        for (line, row) in rows.iter().enumerate() {
            if resized || self.rows.get(line) != Some(row) {
                queue!(update, cursor::MoveTo(0, line as u16), terminal::Clear(terminal::ClearType::CurrentLine))?;
                update.extend_from_slice(row);
            }
        }
        if update.len() > prefix_len {
            queue!(update, terminal::EndSynchronizedUpdate)?;
            output.write_all(&update)?;
            output.flush()?;
        }
        self.width = width;
        self.rows = rows;
        Ok(())
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn refresh_only_paints_changed_rows_and_clears_removed_text() -> Result<()> {
        let mut screen = ViewFrame::default();
        let mut output = Vec::new();
        let first = [b"queue".to_vec(), b"task row".to_vec(), b"buttons".to_vec()];
        screen.paint(&mut output, 40, first.to_vec())?;
        assert_eq!(output.windows(4).filter(|bytes| *bytes == b"\x1b[2K").count(), 3);
        assert!(!output.windows(4).any(|bytes| bytes == b"\x1b[2J"));

        output.clear();
        screen.paint(&mut output, 40, first.to_vec())?;
        assert!(output.is_empty());

        let mut refreshed = first;
        refreshed[1].clear();
        screen.paint(&mut output, 40, refreshed.to_vec())?;
        assert_eq!(output, b"\x1b[?2026h\x1b[2;1H\x1b[2K\x1b[?2026l");

        output.clear();
        screen.paint(&mut output, 29, refreshed.to_vec())?;
        assert_eq!(output.windows(4).filter(|bytes| *bytes == b"\x1b[2K").count(), 3);
        Ok(())
    }
}

/// T6: 이름·실행 탭 이상 요약은 알림 행 왼쪽에, 알림 20칸을 남길 수 있을 때만 붙인다.
/// 붙이면 알림에 남는 폭을 돌려준다. 정상(빈 요약)이거나 좁으면 None이라 행을 차지하지 않는다.
fn names_notice_width(summary: &str, width: usize) -> Option<usize> {
    let needed = summary.width() + 3;
    (!summary.is_empty() && width >= needed + 20).then(|| width - needed)
}

fn render_view(
    output: &mut impl Write,
    frame: &mut ViewFrame,
    values: &Value,
    notifications: &str,
    date: &str,
    style: &Value,
    task: &Value,
    interaction: (&actions::Actions, usize, Option<(&Value, &mut usize)>, Option<i64>),
    names_view: (&str, Option<(&Value, &mut usize, bool)>),
    work_list: Option<&work_list::List>,
) -> Result<Vec<actions::Hit>> {
    use crossterm::{cursor, queue, terminal};
    let (actions, notification_offset, task_detail, selected) = interaction;
    let (names_summary, names_detail) = names_view;
    let (width, height) = terminal::size()?;
    let mut rows = vec![Vec::new(); usize::from(height)];
    let summary = task_line(task, style);
    let subagents = task["subagent_summary"].as_str().unwrap_or(summary.as_str());
    let names_color = style["names"]["color"].as_str().unwrap_or("1;35");
    let mut action_hits = Vec::new();
    if height >= 3 {
        let columns = usize::from(width);
        let body_height = height - 2;
        if let Some(list) = work_list {
            work_list::render_bar(&mut rows[..usize::from(body_height)], width, task, list)?;
        } else if let Some((report, offset, refreshing)) = names_detail {
            names::overlay(&mut rows, width, body_height, report, offset, refreshing)?;
        } else if let Some((task, offset)) = task_detail {
            task_overlay(&mut rows, width, body_height, task, offset, selected, style)?;
        } else if actions.open {
            action_hits.extend(actions.overlay(&mut rows, width, body_height)?);
        } else {
            task_list(&mut rows, width, body_height, task, selected, style)?;
        }
        let system = format!("{} {} {} · {date}", string(values, "sys_cpu"), string(values, "sys_ram"), string(values, "sys_battery"));
        let system_width = unicode_width::UnicodeWidthStr::width(system.as_str());
        let notice_width = columns.saturating_sub(system_width + 3);
        let output = &mut rows[usize::from(height - 2)];
        let notice_width = match names_notice_width(names_summary, notice_width) {
            Some(remaining) => { write!(output, "\x1b[{names_color}m{names_summary}\x1b[0m · ")?; remaining }
            None => notice_width,
        };
        if notice_width >= 20 {
            write!(output, "\x1b[{}m{}\x1b[0m", string(style, "notifications"), plain(notifications, notice_width))?;
            queue!(output, cursor::MoveToColumn((columns - system_width) as u16))?;
            let mut system = plain(&system, system_width);
            for (key, style_key) in [("sys_cpu", "cpu"), ("sys_ram", "ram"), ("sys_battery", "battery")] {
                let value = string(values, key);
                if !value.is_empty() { system = system.replace(&value, &format!("\x1b[{}m{value}\x1b[0m", string(style, style_key))); }
            }
            write!(output, "{system}")?;
        } else { write!(output, "\x1b[{}m{}\x1b[0m", string(style, "notifications"), plain(notifications, columns))?; }
        let row = height - 1;
        let output = &mut rows[usize::from(row)];
        if let Some(list) = work_list {
            let hint = if actions.message.is_empty() { list.hint() } else { actions.message.clone() };
            write!(output, "\x1b[36m{}\x1b[0m", plain(&hint, columns))?;
        } else {
            write!(output, "\x1b[36m{}\x1b[0m", plain(TASK_DETAIL_BUTTON, columns))?;
            let action_start = (unicode_width::UnicodeWidthStr::width(TASK_DETAIL_BUTTON) + 1) as u16;
            let (_, buttons, hits) = actions.bar(width, row, Some(action_start));
            if !buttons.is_empty() {
                queue!(output, cursor::MoveToColumn(hits.first().map(|hit| hit.start).unwrap_or(0)))?;
                write!(output, "{buttons}")?;
                action_hits.extend(hits);
            }
        }
    } else if let Some(list) = work_list {
        work_list::render_bar(&mut rows, width, task, list)?;
    } else if let Some((report, offset, refreshing)) = names_detail {
        names::overlay(&mut rows, width, height, report, offset, refreshing)?;
    } else if let Some((task, offset)) = task_detail {
        task_overlay(&mut rows, width, height, task, offset, selected, style)?;
    } else if actions.open {
        action_hits.extend(actions.overlay(&mut rows, width, height)?);
    } else {
        let width = usize::from(width).saturating_sub(2);
        let mut compact_rows = style["compact"]["rows"]
            .as_array()
            .ok_or("missing compact rows")?.clone();
        if usize::from(height) > compact_rows.len() {
            let before = style["subagents"]["before"].as_str().unwrap_or("notifications");
            let position = compact_rows.iter().position(|row| row.as_str() == Some(before)).unwrap_or(0);
            compact_rows.insert(position, json!("subagents"));
        }
        let visible = compact_rows.len().min(usize::from(height));
        for (index, row) in compact_rows.iter().skip(compact_rows.len() - visible).enumerate() {
            let y = if style["compact"]["align"] == "bottom" {
                height - visible as u16 + index as u16
            } else if style["compact"]["align"] == "edges" && index + 1 == visible {
                height - 1
            } else {
                index as u16
            };
            let (notification_width, buttons, hits) = if row == "notifications" {
                actions.bar(width as u16, y, None)
            } else { (width as u16, String::new(), Vec::new()) };
            let (text, color) = match row.as_str() {
                Some("subagents") => (subagents.to_owned(), string(&style["subagents"], "color")),
                Some("notifications") => {
                    let notification_width = usize::from(notification_width);
                    let text = if unicode_width::UnicodeWidthStr::width(notifications) > notification_width {
                        let mut used = 0;
                        let text = notifications.chars().skip(notification_offset)
                            .take_while(|c| {
                                used += c.width().unwrap_or(0);
                                used <= notification_width.saturating_sub(2)
                            }).collect::<String>();
                        format!("↔ {text}")
                    } else { notifications.to_owned() };
                    (text, string(style, "notifications"))
                }
                Some("metrics_datetime") => {
                    let metrics = format!(
                        "{} {} {}",
                        string(values, "sys_cpu"),
                        string(values, "sys_ram"),
                        string(values, "sys_battery")
                    );
                    let mut date = date.to_owned();
                    while unicode_width::UnicodeWidthStr::width(date.as_str()) > width {
                        date.remove(0);
                    }
                    let remaining = width
                        .saturating_sub(unicode_width::UnicodeWidthStr::width(date.as_str()) + 3);
                    let text = if remaining == 0 {
                        date
                    } else {
                        let metrics = if unicode_width::UnicodeWidthStr::width(metrics.as_str())
                            <= remaining
                        {
                            metrics
                        } else {
                            plain(&metrics, remaining - 1)
                        };
                        format!("{metrics} | {date}")
                    };
                    (text, string(style, "heading"))
                }
                _ => return Err("unknown compact row".into()),
            };
            let output = &mut rows[usize::from(y)];
            let mut notification_width = usize::from(notification_width);
            if let Some(remaining) = names_notice_width(names_summary, notification_width).filter(|_| row == "notifications") {
                write!(output, "\x1b[{names_color}m{names_summary}\x1b[0m · ")?;
                notification_width = remaining;
            }
            let mut text = plain(&text, if row == "notifications" { notification_width } else { width });
            if row == "metrics_datetime" {
                for (key, style_key) in [
                    ("sys_cpu", "cpu"),
                    ("sys_ram", "ram"),
                    ("sys_battery", "battery"),
                ] {
                    let value = string(values, key);
                    if !value.is_empty() {
                        text = text.replace(
                            &value,
                            &format!("\x1b[0;{}m{value}\x1b[0;{color}m", string(style, style_key)),
                        );
                    }
                }
            }
            write!(output, "\x1b[{color}m{text}\x1b[0m")?;
            if !buttons.is_empty() {
                let x = hits.first().map(|hit| hit.start).unwrap_or(0);
                queue!(output, cursor::MoveToColumn(x))?;
                write!(output, "{buttons}")?;
                action_hits.extend(hits);
            }
        }
    }
    if work_list.is_some() && height >= 3 && env::var_os("NO_COLOR").is_some() {
        // The two shared footer rows also use SGR. Keep cursor positioning intact.
        let sgr = regex::bytes::Regex::new(r"\x1b\[[0-9;]*m")?;
        for row in rows.iter_mut().rev().take(2) {
            *row = sgr.replace_all(row, &b""[..]).into_owned();
        }
    }
    frame.paint(output, width, rows)?;
    Ok(action_hits)
}

struct Screen;

impl Screen {
    fn open() -> Result<Self> {
        use crossterm::{cursor, event::EnableMouseCapture, execute, terminal};
        terminal::enable_raw_mode()?;
        let screen = Self;
        execute!(io::stdout(), terminal::EnterAlternateScreen, cursor::Hide, EnableMouseCapture)?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        use crossterm::{cursor, event::DisableMouseCapture, execute, terminal};
        let _ = terminal::disable_raw_mode();
        let _ = execute!(io::stdout(), DisableMouseCapture, cursor::Show, terminal::LeaveAlternateScreen);
    }
}

fn indicators(cache: &Path, ace_inbox: &mut ace_inbox::AceInbox) -> (Value, String, String) {
    let values = metrics();
    let notifications = dock(cache);
    let notifications = match (slack_mentions::latest_notice(), ace_inbox.notice(cache)) {
        (Some(slack), Some(ace)) => format!("{slack} · {ace} · {notifications}"),
        (Some(slack), None) => format!("{slack} · {notifications}"),
        (None, Some(ace)) => format!("{ace} · {notifications}"),
        (None, None) if !notifications.starts_with("알림") => format!("알림 {notifications}"),
        (None, None) => notifications,
    };
    let date = quick("date", &["+%Y-%m-%d %H:%M:%S"]).unwrap_or("시각 미확인".into());
    (values, notifications, date)
}

// The bottom pane has one public data source. It never inherits a status popup's scope.
fn view() -> Result<()> {
    use crossterm::{event, terminal};
    use std::os::unix::process::CommandExt;
    use work_list::BarInput;

    let style = load_view()?;
    let started_image = env::current_exe()?.canonicalize()?;
    let adapter = hud_adapter();
    let python = home().join(string(&style["subagents"], "python_relative_path"));
    let timeout = style["task"]["queue_timeout_seconds"].as_u64().unwrap_or(4).to_string();
    let deadline = Duration::from_secs(style["task"]["adapter_timeout_seconds"].as_u64().unwrap_or(8));
    let cache = env::var_os("VIBE_CACHE_DIR").map(PathBuf::from).unwrap_or(home().join(".cache/vibe"));
    let mut inbox = ace_inbox::AceInbox::default();
    let mut actions = actions::Actions::new(&style["actions"])?;
    let mut screen = Screen::open()?;
    let mut frame = ViewFrame::default();
    let mut list = work_list::List::default();
    let mut popup: Option<work_list::Popup> = None;
    let mut task = json!({"state":"loading"});
    let mut pending: Option<Receiver<Value>> = None;
    let mut next_queue = Instant::now();
    let mut next_metrics = Instant::now();
    let mut footer = (Value::Null, String::new(), String::new());
    let mut redraw = true;
    loop {
        if let Some(detail) = &popup {
            let before = list.clone();
            if !detail.sync(&mut list) { popup = None; }
            redraw |= list != before;
        } else if let Some(receiver) = &pending {
            match receiver.try_recv() {
                Err(TryRecvError::Empty) => {}
                reply => {
                    task = reply.unwrap_or_else(|_| json!({"state":"failed"}));
                    pending = None;
                    redraw = true;
                }
            }
        } else if Instant::now() >= next_queue {
            let (send, receive) = mpsc::channel();
            pending = Some(receive);
            next_queue = Instant::now() + Duration::from_secs(20);
            let (script, python, timeout) = (adapter.clone(), python.clone(), timeout.clone());
            thread::spawn(move || {
                let raw = run(python.to_str().unwrap_or_default(),
                    &["-B", script.to_str().unwrap_or_default(), "--bar-queue", &timeout], deadline);
                let _ = send.send(queue_display_snapshot(raw.as_deref().unwrap_or_default()));
            });
        }
        if Instant::now() >= next_metrics {
            footer = indicators(&cache, &mut inbox);
            next_metrics = Instant::now() + Duration::from_secs(5);
            redraw = true;
        }
        if redraw {
            render_view(&mut io::stdout(), &mut frame, &footer.0, &footer.1, &footer.2, &style,
                &task, (&actions, 0, None, None), ("", None), Some(&list))?;
            redraw = false;
        }
        let wake = if pending.is_some() || popup.is_some() {
            next_metrics.min(Instant::now() + Duration::from_millis(75))
        } else { next_metrics.min(next_queue) };
        if !event::poll(wake.saturating_duration_since(Instant::now()))? { continue; }
        let input = event::read()?;
        if matches!(input, event::Event::Resize(..)) { redraw = true; continue; }
        if popup.is_some() { continue; }
        match work_list::bar_input(&input) {
            BarInput::Ignore => continue,
            BarInput::Exit => return Ok(()),
            BarInput::Move { up } => {
                actions.message.clear();
                work_list::move_bar(&task, &mut list, up, terminal::size()?.1);
            }
            BarInput::ResetEmpty => list.reset_empty(&task),
            BarInput::Open => {
                if let Some(pane) = view_pane() {
                    match work_list::Popup::open(&pane, &task, &list) {
                        Ok(opened) => { popup = opened; actions.message.clear(); }
                        Err(_) => actions.message = "작업 상세 팝업 열기 실패".into(),
                    }
                }
            }
            BarInput::Refresh if pending.is_some() => actions.message = "조회 중 · 갱신 보류".into(),
            BarInput::Refresh => match bar::refresh_command(&started_image) {
                Ok(mut command) => {
                    drop(screen);
                    let _error = command.exec();
                    screen = Screen::open()?;
                    frame = ViewFrame::default();
                    actions.message = "실행기 갱신 실패 · 기존 화면 유지".into();
                }
                Err(_) => actions.message = "새 독립 설치판 미확인 · 기존 화면 유지".into(),
            },
        }
        redraw = true;
    }
}

fn status_popup(args: &[String]) -> Result<()> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
    use crossterm::{event, terminal};
    let style = load_view()?;
    let mut actions = actions::Actions::new(&style["actions"])?;
    let options = popup_options(args)?;
    let own_pane = view_pane();
    let scope_file = own_pane.as_deref().and_then(|pane| scope_path(pane).ok());
    let read_scope = || own_pane.as_deref().and_then(|pane|
        live_scope(pane, options.as_ref(), scope_file.as_deref()).ok());
    let mut scope = read_scope();
    let mut next_check = Instant::now() + QUEUE_REFRESH_INTERVAL;
    let mut opted_in = options.is_some();
    let mut notification_offset = 0;
    let mut task_open = false;
    let mut detail_expanded = false;
    let mut task_offset = 0;
    let mut selected_task = None;
    let mut follow_queue_top = true;
    let mut queue = QueueRefresh::new();
    let mut task = json!({"state":"unconnected","reason":"공식 부모 연결 미확인"});
    let mut confirmed = Vec::<(i64, String)>::new();
    let mut subagent_pending: Option<Receiver<String>> = None;
    let mut subagents = "서브 TUI 연결 미확인".to_owned();
    let mut show_subagents = false;
    let mut names = names::NameRefresh::new();
    let mut names_open = false;
    let mut names_offset = 0;
    let _screen = Screen::open()?;
    let mut output = io::stdout();
    let mut frame = ViewFrame::default();
    let cache = env::var_os("VIBE_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or(home().join(".cache/vibe"));
    let mut ace_inbox = ace_inbox::AceInbox::default();
    loop {
        opted_in |= scope_file.as_ref().is_some_and(|path| path.exists());
        let parent_pane = scope.as_ref().and_then(|scope| scope["parent_pane"].as_str().map(str::to_owned));
        names.poll(&style["names"], own_pane.as_deref(), parent_pane.as_deref());
        hide_confirmed(&mut task, &confirmed);
        if !task_open { detail_expanded = false; }
        task["expanded"] = json!(detail_expanded);
        if refresh_selection(&task, follow_queue_top && !task_open, &mut selected_task) {
            task_open = false;
            task_offset = 0;
        }
        if let (None, Some(mut scope)) = (&subagent_pending, scope.clone()) {
            let style = style.clone();
            let (send, receive) = mpsc::channel();
            subagent_pending = Some(receive);
            thread::spawn(move || { let _ = send.send(subagent_line(&mut scope, &style)); });
        }
        task["subagent_summary"] = json!(subagents);
        if show_subagents { task["subagents"] = task["subagent_summary"].clone(); }
        if opted_in && scope.is_none() { task["reason"] = json!("저장된 scope/현재 TUI 검증 실패"); }
        let (values, notifications, date) = indicators(&cache, &mut ace_inbox);
        let notices = if actions.message.is_empty() { notifications.clone() }
            else { format!("{} · {notifications}", actions.message) };
        notification_offset = notification_offset.min(notices.chars().count().saturating_sub(1));
        let mut action_hits = render_view(&mut output, &mut frame, &values, &notices, &date, &style, &task, (&actions, notification_offset, task_open.then_some((&task, &mut task_offset)), selected_task),
            (&names::summary(&names.report), names_open.then_some((&names.report, &mut names_offset, names.refreshing()))),
            None)?;
        let mut rendered_size = terminal::size()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let updated = queue.poll(scope.as_mut(), &style, &mut task);
            let names_updated = names.poll(&style["names"], own_pane.as_deref(), parent_pane.as_deref());
            let action_updated = actions.poll();
            let subagent_updated = match subagent_pending.as_ref().map(Receiver::try_recv) {
                Some(Ok(summary)) => {
                    subagents = summary;
                    subagent_pending = None;
                    true
                }
                Some(Err(TryRecvError::Disconnected)) => {
                    subagents = "서브 조회 실패".into();
                    subagent_pending = None;
                    true
                }
                _ => false,
            };
            if updated || subagent_updated || Instant::now() >= next_check {
                let live = read_scope();
                next_check = Instant::now() + QUEUE_REFRESH_INTERVAL;
                if queue.rebind(&mut scope, live, &mut task) {
                    subagent_pending = None;
                    subagents = "서브 TUI 연결 미확인".into();
                    confirmed.clear();
                    selected_task = None;
                    task_open = false;
                    task_offset = 0;
                    follow_queue_top = true;
                    break;
                }
            }
            if updated || names_updated || action_updated || subagent_updated {
                if let Some((id, version)) = actions.take_confirmed_completion() {
                    confirmed.push((id, version));
                }
                hide_confirmed(&mut task, &confirmed);
                if refresh_selection(&task, follow_queue_top && !task_open, &mut selected_task) {
                    task_open = false;
                    task_offset = 0;
                    detail_expanded = false;
                }
                task["expanded"] = json!(detail_expanded);
                task["subagent_summary"] = json!(subagents);
                if show_subagents { task["subagents"] = json!(subagents); }
                let notice = if actions.message.is_empty() { notifications.clone() }
                    else { format!("{} · {notifications}", actions.message) };
                action_hits = render_view(&mut output, &mut frame, &values, &notice, &date, &style, &task, (&actions, notification_offset, task_open.then_some((&task, &mut task_offset)), selected_task),
                    (&names::summary(&names.report), names_open.then_some((&names.report, &mut names_offset, names.refreshing()))),
                    None)?;
                rendered_size = terminal::size()?;
            }
            let wait = deadline.min(next_check).saturating_duration_since(Instant::now());
            if event::poll(if scope.is_some() || actions.busy() { wait.min(Duration::from_millis(75)) } else { wait })? {
                let was_open = task_open;
                let input = event::read()?;
                match input {
                    // T1: 이름 점검 상세. 열 때 즉시 한 번 다시 읽고, 이름·탭은 바꾸지 않는다.
                    Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc && names_open => {
                        names_open = false;
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && matches!(key.code, KeyCode::Char('n' | 'ㅜ')) => {
                        names_open = !names_open; names_offset = 0;
                        if names_open { names.force(); task_open = false; actions.close(); }
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && names_open && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k' | 'ㅓ' | 'ㅏ')) => {
                        names_offset = if matches!(key.code, KeyCode::Up | KeyCode::Char('k' | 'ㅏ')) { names_offset.saturating_sub(1) } else { names_offset.saturating_add(1) };
                    }
                    Event::Key(key) if names_open && !matches!(key.code, KeyCode::Char('t' | 'a' | 'q' | 'Q')) => (),
                    Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc && task_open => {
                        task_open = false;
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Char('t') => {
                        task_open = !task_open; task_offset = 0; actions.close(); names_open = false;
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Char('c') && !actions.open => {
                        if !selection_owned(&task, selected_task) { actions.message = "선택 요청은 다른 배정 대화의 조회 항목입니다 · 원담당 대화에서 확인하세요".into(); }
                        else if let Some(record) = completed_selection(&task, selected_task) {
                            if task_open { actions.confirm_completion(record, scope.as_ref()); }
                            else {
                                task_open = true; task_offset = 0;
                                actions.message = format!("#{} 완료 결과를 읽은 뒤 c 또는 완료 확인 버튼을 선택하세요 · 아직 확인하지 않음", record["id"]);
                            }
                        } else { actions.message = "선택한 작업은 완료 확인 대상이 아닙니다 · 완료·확인대기 작업을 선택하세요".into(); }
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && task_open && key.code == KeyCode::Char('s') => {
                        detail_expanded = true; task["expanded"] = json!(true);
                        show_subagents = !show_subagents;
                        task["subagents"] = json!(if show_subagents {
                            task["subagent_summary"].as_str().unwrap_or("서브 TUI 연결 미확인")
                        } else { "표시 안 함" });
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && task_open && key.code == KeyCode::Char('v') => {
                        detail_expanded = !detail_expanded; task["expanded"] = json!(detail_expanded); task_offset = 0;
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && task_open && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k' | 'ㅓ' | 'ㅏ')) => {
                        task_offset = if matches!(key.code, KeyCode::Up | KeyCode::Char('k' | 'ㅏ')) { task_offset.saturating_sub(1) } else { task_offset.saturating_add(1) };
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc && actions.open => {
                        actions.close();
                    }
                    Event::Key(key)
                        if key.kind == KeyEventKind::Press
                            && matches!(key.code, KeyCode::Char('q' | 'Q') | KeyCode::Esc) =>
                    {
                        if scope.is_some() && options.is_none() {
                            if let Some(path) = &scope_file {
                                let _ = fs::remove_file(path);
                                let _ = fs::remove_file(path.with_extension("observation.json"));
                            }
                        }
                        return Ok(())
                    }
                    Event::Resize(_, _) => {
                        // Redraw before accepting any click at the new terminal size.
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Char('a') => { task_open = false; names_open = false; actions.toggle(); },
                    Event::Key(_) if task_open => (),
                    Event::Key(key) if key.kind == KeyEventKind::Press && !actions.open && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k' | 'ㅓ' | 'ㅏ')) => {
                        task_offset = 0;
                        if let Some(records) = task["records"].as_array().filter(|records| !records.is_empty()) {
                            let position = records.iter().position(|record| record["id"].as_i64() == selected_task).unwrap_or(0);
                            let next = if matches!(key.code, KeyCode::Up | KeyCode::Char('k' | 'ㅏ')) { position.saturating_sub(1) } else { (position + 1).min(records.len() - 1) };
                            selected_task = records[next]["id"].as_i64();
                            follow_queue_top = next == 0;
                        }
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press && matches!(key.code, KeyCode::Tab | KeyCode::BackTab) =>
                        actions.select(key.code == KeyCode::Tab),
                    Event::Key(key) if key.kind == KeyEventKind::Press && actions.open && matches!(key.code, KeyCode::Left | KeyCode::Right) =>
                        actions.select(key.code == KeyCode::Right),
                    Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Enter => {
                        if !actions.open {
                            task_open = true; task_offset = 0;
                        } else if let Some(index) = actions.selected().filter(|index| action_hits.iter().any(|hit| hit.action == Some(*index))) {
                            if !selection_owned(&task, selected_task) { actions.message = "선택 요청은 조회 전용 · 연결 대화와 배정이 일치할 때 요청 버튼을 사용할 수 있습니다".into(); }
                            else { actions.submit(index, scope.as_ref()); }
                        }
                    }
                    Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                        if terminal::size()? == rendered_size {
                            if task_open && rendered_size.1 >= 3 && mouse.row == rendered_size.1 - 3
                                && usize::from(mouse.column) < unicode_width::UnicodeWidthStr::width(COMPLETION_BUTTON) {
                                if let Some(record) = completed_selection(&task, selected_task) { actions.confirm_completion(record, scope.as_ref()); }
                            } else if !task_open && !names_open && !actions.open && mouse.row >= 2 && mouse.row < rendered_size.1.saturating_sub(2) {
                                let clicked = if matches!(task["view"].as_str(), Some("company" | "unified")) {
                                    company_queue_page(&task, usize::from(rendered_size.0), usize::from(rendered_size.1.saturating_sub(4)), selected_task, &style["queue"])
                                        .get(usize::from(mouse.row - 2)).map(|(id, _)| *id)
                                } else {
                                    let index = task_page(&task, selected_task, rendered_size.1.saturating_sub(2)) + usize::from(mouse.row - 2);
                                    task["records"].as_array().and_then(|records| records.get(index)).and_then(|record| record["id"].as_i64())
                                };
                                if let Some(id) = clicked {
                                    selected_task = Some(id); task_open = true; task_offset = 0;
                                }
                            } else if rendered_size.1 >= 3 && mouse.row == rendered_size.1 - 1
                                && usize::from(mouse.column) < unicode_width::UnicodeWidthStr::width(TASK_DETAIL_BUTTON) {
                                task_open = !task_open; task_offset = 0; actions.close(); names_open = false;
                            } else if let Some(hit) = action_hits.iter().find(|hit| hit.row == mouse.row && mouse.column >= hit.start && mouse.column < hit.end) {
                                if let Some(index) = hit.action {
                                    if !selection_owned(&task, selected_task) { actions.message = "선택 요청은 조회 전용 · 연결 대화와 배정이 일치할 때 요청 버튼을 사용할 수 있습니다".into(); }
                                    else { actions.submit(index, scope.as_ref()); }
                                }
                                else { actions.toggle(); }
                            }
                        }
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press
                        && matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Home) => {
                        let notification_length = notifications.chars().count()
                            + if actions.message.is_empty() { 0 } else { actions.message.chars().count() + 3 };
                        notification_offset = match key.code {
                            KeyCode::Left => notification_offset.saturating_sub(1),
                            KeyCode::Right => (notification_offset + 1).min(notification_length.saturating_sub(1)),
                            _ => 0,
                        };
                    }
                    _ => (),
                }
                if was_open && !task_open {
                    follow_queue_top = true;
                    task_offset = 0;
                    refresh_selection(&task, true, &mut selected_task);
                }
                let notifications = if actions.message.is_empty() { notifications.clone() }
                    else { format!("{} · {notifications}", actions.message) };
                action_hits = render_view(&mut output, &mut frame, &values, &notifications, &date, &style, &task, (&actions, notification_offset, task_open.then_some((&task, &mut task_offset)), selected_task),
                    (&names::summary(&names.report), names_open.then_some((&names.report, &mut names_offset, names.refreshing()))),
                    None)?;
                rendered_size = terminal::size()?;
            }
        }
    }
}

fn main() {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let result = match args.first().map(String::as_str) {
        Some("config-check") => (|| -> Result<()> {
            let view = load_view()?;
            let bar = load_bar(&view)?;
            println!("{}", json!({"bar_refresh":2,"heading":view["queue"]["heading"],"max_rows":view["queue"]["max_rows"],"target_content_rows":bar["target_content_rows"],"view_path":home().join(".config/herdr/view.json"),"bar_path":home().join(".config/herdr/bar.json")}));
            Ok(())
        })(),
        Some("status") => {
            status(args.iter().any(|s| s == "--sidebar-only"));
            Ok(())
        }
        Some("notify") if args.len() == 1 => notify(None),
        Some("notify") if args.len() == 3 && args[1] == "--test" => notify(Some(&args[2])),
        Some("focus-alert") if args.len() == 2 => completion_alert::focus(&args[1]),
        Some("slack-mentions") => slack_mentions::poll(&args[1..]),
        Some("usage") => usage(),
        Some("status-popup") => status_popup(&args[1..]),
        Some("view") if args.len() == 1 => match env::var_os(work_list::POPUP_SOCKET) {
            Some(path) => work_list::popup(path.into()),
            None => view(),
        },
        Some("bar") => bar::entry(&args[1..]),
        _ => Err(
            "usage: vibe-herdr status [--sidebar-only] | notify [--test done|blocked] | slack-mentions <aside> <profile> <team> <user> <state> | usage | view | status-popup"
                .into(),
        ),
    };
    if let Err(error) = result {
        eprintln!("vibe-herdr: {error}");
        std::process::exit(1);
    }
}
