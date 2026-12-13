//! Manual, bounded layout repair. Never replaces a terminal or closes a pane.
use super::{rpc_timeout, string, Result};
use fs2::FileExt;
use serde_json::{json, Value};
use std::env;
use std::fs::OpenOptions;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn call(method: &str, params: Value) -> Result<Value> {
    rpc_timeout(method, params, Duration::from_secs(5))
}

// Only the running bar may request an in-place refresh. No pane mutation RPCs.
fn installed_image(home: &Path, current: &Path) -> Result<PathBuf> {
    let link = home.join(".config/herdr/vibe-herdr");
    let image = link.canonicalize()?;
    let root = home.join(".local/share/herdr/custom").canonicalize()?;
    let bundle = image.parent().ok_or("missing bundle")?;
    if bundle.parent() != Some(root.as_path()) || image.file_name() != link.file_name()
        || image == current {
        return Err("no different installed bar".into());
    }
    let owner = home.metadata()?.uid();
    let hud = bundle.join("hud.py");
    for path in [root.as_path(), bundle, &image, &hud] {
        let meta = path.symlink_metadata()?;
        if meta.uid() != owner || meta.mode() & 0o022 != 0 || meta.is_symlink() {
            return Err("untrusted bar bundle".into());
        }
    }
    if !image.is_file() || !hud.is_file() || image.metadata()?.mode() & 0o100 == 0 {
        return Err("incomplete bar bundle".into());
    }
    Ok(image)
}

pub(super) fn refresh_command(current: &Path) -> Result<std::process::Command> {
    let home = super::home();
    let link = home.join(".config/herdr/vibe-herdr");
    if env::args_os().next().as_deref() != Some(link.as_os_str())
        || env::var_os("VIBE_HERDR_HUD_ADAPTER").is_some() {
        return Err("not this installed view".into());
    }
    let image = installed_image(&home, current)?;
    let check = super::run(image.to_str().ok_or("invalid bar path")?,
        &["config-check"], Duration::from_secs(2))?;
    if serde_json::from_str::<Value>(&check)?["bar_refresh"] != 2
        || installed_image(&home, current)? != image {
        return Err("independent bar version changed or unsupported".into());
    }
    let mut command = std::process::Command::new(image);
    use std::os::unix::process::CommandExt;
    command.arg0(link);
    command.arg("view");
    Ok(command)
}

#[test]
fn refresh_accepts_only_a_different_complete_private_bundle() {
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    let home = env::temp_dir().join(format!("herdr-refresh-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let link = home.join(".config/herdr/vibe-herdr");
    let dir = home.join(".local/share/herdr/custom/release");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::create_dir_all(&dir).unwrap();
    let image = dir.join("vibe-herdr");
    let hud = dir.join("hud.py");
    let current = env::current_exe().unwrap();
    fs::write(&image, b"fixture").unwrap();
    fs::set_permissions(&image, fs::Permissions::from_mode(0o700)).unwrap();
    symlink(&image, &link).unwrap();
    assert!(installed_image(&home, &current).is_err());
    fs::write(&hud, b"").unwrap();
    assert_eq!(installed_image(&home, &current).unwrap(), image.canonicalize().unwrap());
    assert!(installed_image(&home, &image.canonicalize().unwrap()).is_err());
    fs::set_permissions(&hud, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(installed_image(&home, &current).is_err());
    fs::remove_file(&hud).unwrap();
    symlink(&image, &hud).unwrap();
    assert!(installed_image(&home, &current).is_err());
    fs::remove_dir_all(home).unwrap();
}

fn without(node: &Value, bar: &str) -> Option<Value> {
    if node["type"] == "pane" {
        return (node["pane_id"] != bar).then(|| node.clone());
    }
    if node["type"] != "split" {
        return None;
    }
    match (without(&node["first"], bar), without(&node["second"], bar)) {
        (Some(first), Some(second)) => Some(json!({"type":"split","direction":node["direction"],
            "ratio":node["ratio"],"first":first,"second":second})),
        (first, second) => first.or(second),
    }
}

fn same_shape(a: &Value, b: &Value) -> bool {
    if a["type"] == "pane" {
        return b["type"] == "pane" && a["pane_id"] == b["pane_id"];
    }
    b["type"] == "split"
        && a["direction"] == b["direction"]
        && (a["ratio"].as_f64().unwrap_or(-1.0) - b["ratio"].as_f64().unwrap_or(-2.0)).abs()
            < 0.00001
        && same_shape(&a["first"], &b["first"])
        && same_shape(&a["second"], &b["second"])
}

// The plugin label narrows the candidates. Only the HUD may be probed for its executable.
fn check_bar(pane: &Value) -> Result<()> {
    let info = call("pane.process_info", json!({"pane_id":pane["pane_id"]}))?;
    let processes = info["process_info"]["foreground_processes"].as_array()
        .ok_or("상태 실행기를 확인할 수 없습니다")?;
    let exe = env::current_exe()?.canonicalize()?;
    let matches = processes.iter().filter(|process| {
        let Some(argv) = process["argv"].as_array() else { return false; };
        process["name"] == "vibe-herdr" && argv.len() == 2 && argv[1] == "view"
            && argv[0].as_str().is_some_and(|path| Path::new(path).is_absolute()
                && Path::new(path).canonicalize().is_ok_and(|path| path == exe))
    }).count();
    if matches != 1 { return Err("하단 실행기를 유일하게 확인하지 못했습니다".into()); }
    Ok(())
}

fn members(tab: &str, layout: &Value) -> Result<Vec<Value>> {
    let workspace = layout["workspace_id"].as_str().filter(|id| !id.is_empty())
        .ok_or("탭 작업공간을 확인할 수 없습니다")?;
    let result = call("pane.list", json!({"workspace_id":workspace}))?;
    let mut panes = Vec::new();
    for pane in result["panes"].as_array().ok_or("탭 배치를 확인할 수 없습니다")?
        .iter().filter(|pane| pane["tab_id"] == tab) {
        if pane["workspace_id"] != workspace || string(pane, "terminal_id").is_empty()
            || string(pane, "pane_id").is_empty() {
            return Err("탭 terminal ID가 불명확합니다".into());
        }
        panes.push(json!({"pane_id":pane["pane_id"], "terminal_id":pane["terminal_id"],
                          "label":pane["label"]}));
    }
    Ok(panes)
}

fn verify_terminals(tab: &str, layout: &Value, work: &[Value]) -> Result<()> {
    let current = members(tab, layout)?;
    if work.iter().any(|old| !current.iter().any(|pane| pane["pane_id"] == old["pane_id"]
        && pane["terminal_id"] == old["terminal_id"])) {
        return Err("작업 terminal ID가 변경되었습니다".into());
    }
    Ok(())
}

fn export(tab: &str) -> Result<Value> {
    Ok(call("layout.export", json!({"tab_id":tab}))?["layout"].clone())
}

fn required_work_rows(node: &Value, minimum: u64) -> Result<u64> {
    match node["type"].as_str() {
        Some("pane") => Ok(minimum),
        Some("split") => {
            let first = required_work_rows(&node["first"], minimum)?;
            let second = required_work_rows(&node["second"], minimum)?;
            if node["direction"] != "down" { return Ok(first.max(second)); }
            let ratio = node["ratio"].as_f64().filter(|v| v.is_finite() && *v > 0.0 && *v < 1.0)
                .ok_or("작업 분할 비율을 확인할 수 없습니다")?;
            Ok((first as f64 / ratio).max(second as f64 / (1.0 - ratio)).ceil() as u64)
        },
        _ => Err("작업 분할의 최소 높이를 확인할 수 없습니다".into()),
    }
}

fn desired_size(pane: &str, tree: &Value, config: &Value) -> Result<(f64, u64)> {
    let layout = call("pane.layout", json!({"pane_id":pane}))?["layout"].clone();
    let height = layout["area"]["height"].as_u64().ok_or("탭 높이를 확인할 수 없습니다")?;
    let rows = config["target_content_rows"].as_u64().ok_or("목표 내용 높이가 없습니다")?
        + config["pane_border_rows"].as_u64().ok_or("테두리 높이가 없습니다")?;
    let work_rows = required_work_rows(tree, config["minimum_work_rows"].as_u64().ok_or("작업 최소 높이가 없습니다")?)?;
    if rows == 0 || height < rows + work_rows {
        return Err("화면이 작아 설정된 상태 높이와 기존 작업 pane의 최소 높이를 함께 보존할 수 없습니다. 기존 배치를 유지합니다".into());
    }
    let ratio = (height - rows) as f64 / height as f64;
    let minimum = config["ratio_limits"]["min"].as_f64().ok_or("최소 비율이 없습니다")?;
    let maximum = config["ratio_limits"]["max"].as_f64().ok_or("최대 비율이 없습니다")?;
    if ratio < minimum || ratio > maximum {
        return Err("목표 높이가 정의된 비율 범위를 벗어납니다. 기존 배치를 유지합니다".into());
    }
    Ok((ratio, rows))
}

fn measured_height(pane: &str, expected: u64) -> Result<u64> {
    let layout = call("pane.layout", json!({"pane_id":pane}))?["layout"].clone();
    let rect = layout["panes"].as_array().and_then(|panes|
        panes.iter().find(|item| item["pane_id"] == pane)).ok_or("상태 pane 크기를 확인할 수 없습니다")?["rect"].clone();
    let height = rect["height"].as_u64().ok_or("상태 pane 높이가 없습니다")?;
    if height != expected || rect["width"] != layout["area"]["width"] {
        return Err(format!("목표 외곽 {expected}행·전체 폭이 적용되지 않았습니다(실측 {height}행). Herdr의 세밀한 분할 비율 지원을 확인하세요. 요청 접수를 높이 축소 성공으로 처리하지 않습니다").into());
    }
    Ok(height)
}

fn park(pane: &str, workspace: &str, config: &Value) -> Result<()> {
    let result = call(
        "pane.move",
        json!({"pane_id":pane,"destination":{"type":"new_tab",
        "workspace_id":workspace,"label":config["temporary_tab_label"]},"focus":false}),
    )?;
    if result["move_result"]["changed"] != true {
        return Err(format!("pane 이동이 적용되지 않았습니다: {result}").into());
    }
    Ok(())
}

fn move_back(pane: &str, tab: &str, target: &str, direction: &str, ratio: f64) -> Result<()> {
    let result = call(
        "pane.move",
        json!({"pane_id":pane,"destination":{"type":"tab","tab_id":tab,
        "target_pane_id":target,"split":direction,"ratio":ratio},"focus":false}),
    )?;
    if result["move_result"]["changed"] != true {
        return Err(format!("pane 복귀가 적용되지 않았습니다: {result}").into());
    }
    Ok(())
}

fn ensure(tab: &str, config: &Value) -> Result<Value> {
    let original = export(tab)?;
    if original["zoomed"] == true {
        return Err("확대된 탭은 재배치하지 않습니다. 먼저 확대를 해제하세요".into());
    }
    let mut bars = Vec::new();
    let mut work = Vec::new();
    for pane in members(tab, &original)? {
        if pane["label"] == "현재 상태 · TUI" {
            check_bar(&pane)?;
            bars.push(string(&pane, "pane_id"));
        } else {
            work.push(pane);
        }
    }
    if bars.len() > 1 {
        return Err("상태 TUI가 두 개 이상입니다. 기존 pane을 닫지 않고 중단합니다".into());
    }
    if work.is_empty() {
        return Err("작업 pane이 없습니다. 기존 화면을 유지합니다".into());
    }
    let previous_bar = bars.first().cloned();
    let worktree = without(&original["root"], previous_bar.as_deref().unwrap_or(""))
        .ok_or("작업 분할이 없습니다")?;
    let (ratio, target_rows) = desired_size(&string(&work[0], "pane_id"), &worktree, config)?;
    let correctly_placed = previous_bar.as_ref().is_some_and(|bar| {
        original["root"]["type"] == "split"
            && original["root"]["direction"] == config["direction"]
            && original["root"]["second"]["pane_id"] == *bar
            && same_shape(&original["root"]["first"], &worktree)
    });
    if correctly_placed {
        call(
            "layout.set_split_ratio",
            json!({"tab_id":tab,"path":[],"ratio":ratio}),
        )?;
        let current = export(tab)?;
        if current["focused_pane_id"] != original["focused_pane_id"]
            || !same_shape(&current["root"]["first"], &worktree)
            || current["root"]["second"]["pane_id"] != previous_bar.as_deref().unwrap()
        {
            return Err("기존 상태 분할 보존 검증에 실패했습니다".into());
        }
        verify_terminals(tab, &current, &work)?;
        let height = measured_height(previous_bar.as_deref().unwrap(), target_rows)?;
        return Ok(json!({"tab_id":tab,"pane_id":previous_bar,"ratio":ratio,"height_rows":height,"status":"reused"}));
    }
    if work.len() > 2 {
        return Err(
            "새 배치는 작업 pane 1~2개인 탭만 지원합니다. 기존 분할을 유지하고 중단합니다".into(),
        );
    }
    let (anchor, secondary, direction, split_ratio) = if work.len() == 1 {
        (string(&worktree, "pane_id"), None, String::new(), 0.5)
    } else {
        if worktree["first"]["type"] != "pane" || worktree["second"]["type"] != "pane" {
            return Err("지원하지 않는 분할입니다. 기존 화면을 유지합니다".into());
        }
        (
            string(&worktree["first"], "pane_id"),
            Some(string(&worktree["second"], "pane_id")),
            string(&worktree, "direction"),
            worktree["ratio"].as_f64().ok_or("분할 비율이 없습니다")?,
        )
    };
    if anchor.is_empty() {
        return Err("작업 pane을 식별하지 못했습니다".into());
    }
    let mut parked = Vec::new();
    let outcome = (|| -> Result<Value> {
        let bar = {
            if let Some(bar) = &previous_bar {
                parked.push((bar.clone(),format!("herdr pane move {bar} --tab {tab} --split {} --target-pane {anchor} --ratio {ratio} --no-focus",string(config,"direction"))));
                park(bar, &string(&original, "workspace_id"), config)?;
            }
            if let Some(second) = &secondary {
                parked.push((second.clone(),format!("herdr pane move {second} --tab {tab} --split {direction} --target-pane {anchor} --ratio {split_ratio} --no-focus")));
                park(second, &string(&original, "workspace_id"), config)?;
            }
            let bar = if let Some(bar) = &previous_bar {
                move_back(bar, tab, &anchor, &string(config, "direction"), ratio)?;
                bar.clone()
            } else {
                let result = call(
                    "plugin.pane.open",
                    json!({"plugin_id":config["plugin_id"],"entrypoint":config["entrypoint"],
                "placement":config["placement"],"target_pane_id":anchor,"direction":config["direction"],"focus":false}),
                )?;
                let bar = string(&result["plugin_pane"]["pane"], "pane_id");
                if bar.is_empty() {
                    return Err(
                        format!("상태 pane 생성 응답을 확인할 수 없습니다: {result}").into(),
                    );
                }
                bar
            };
            if let Some(second) = &secondary {
                move_back(second, tab, &anchor, &direction, split_ratio)?;
            }
            bar
        };
        call(
            "layout.set_split_ratio",
            json!({"tab_id":tab,"path":[],"ratio":ratio}),
        )?;
        let current = export(tab)?;
        if current["root"]["direction"] != config["direction"]
            || current["root"]["second"]["pane_id"] != bar
            || !same_shape(&current["root"]["first"], &worktree)
        {
            return Err("분할 보존 검증에 실패했습니다".into());
        }
        verify_terminals(tab, &current, &work)?;
        let height = measured_height(&bar, target_rows)?;
        if current["focused_pane_id"] != original["focused_pane_id"] {
            return Err("배치 중 선택이 바뀌어 추가 포커스 조작을 중단했습니다".into());
        }
        Ok(json!({"tab_id":tab,"pane_id":bar,"ratio":ratio,"height_rows":height,"status":"restored"}))
    })();
    outcome.map_err(|error| {
        let current = members(tab, &original).unwrap_or_default();
        let recovery = parked.iter().filter_map(|(pane,command)| {
            (!current.iter().any(|item| item["pane_id"] == *pane)).then_some(command.clone())
        }).collect::<Vec<_>>().join("\n");
        if recovery.is_empty() { error } else {
            format!("{error}\n임시 이동한 pane이 남아 있습니다. 먼저 원래 탭으로 복귀한 뒤 다시 배치하세요:\n{recovery}").into()
        }
    })
}

pub(super) fn entry(args: &[String]) -> Result<()> {
    let tab = match args {
        [command, flag, tab] if command == "ensure" && flag == "--tab" => tab.clone(),
        [command, flag] if command == "ensure" && flag == "--current" => {
            let context: Value = serde_json::from_str(
                &env::var("HERDR_PLUGIN_CONTEXT_JSON").unwrap_or("{}".into()),
            )?;
            context["tab_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .or_else(|| env::var("HERDR_TAB_ID").ok())
                .ok_or("현재 탭 문맥이 없습니다. bar ensure --tab <ID>로 지정하세요")?
        }
        _ => return Err("사용법: vibe-herdr bar ensure --current|--tab <ID>".into()),
    };
    let view = super::load_view()?;
    let config = super::load_bar(&view)?;
    let socket = PathBuf::from(env::var("HERDR_SOCKET_PATH")?);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(socket.with_extension("vibe-bar.lock"))?;
    lock.try_lock_exclusive()
        .map_err(|_| "다른 상태 배치 명령이 실행 중입니다. 잠시 후 다시 실행하세요")?;
    let outcome = ensure(&tab, &config);
    match outcome {
        Ok(result) => { println!("{result}"); Ok(()) },
        Err(error) => Err(format!("{error}\n기존 작업 pane은 닫지 않았습니다. 현재 위치 확인: herdr pane list\n다시 배치: ~/.config/herdr/vibe-herdr bar ensure --tab {tab}").into()),
    }
}
