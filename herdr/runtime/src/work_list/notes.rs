//! Only the detail process resolves a selected root's explicit note. No vault index.
use super::{id, nonempty, roots, Value};
use regex::Regex;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

const OUTSIDE: &str = "경로 범위 불일치";
const UNREADABLE: &str = "노트 읽기 미확인";
const LIMIT: u64 = 1_048_576;
type Checked<T> = Result<T, &'static str>;

#[derive(Default)]
pub(super) struct Note {
    pub notice: Option<&'static str>,
    pub overview: Vec<String>,
    pub todo: Vec<String>,
    pub checks: Vec<String>,
    pub history: Vec<String>,
    pub issues: Vec<String>,
    pub status: Option<String>,
}

#[derive(PartialEq)]
struct Stamp {
    path: PathBuf,
    device: u64,
    inode: u64,
    modified: SystemTime,
    size: u64,
}

pub(super) struct Cache {
    home: PathBuf,
    selected: Option<i64>,
    entries: HashMap<i64, (Stamp, Note)>,
    error: Note,
}

fn io_notice(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "연결 파일 없음",
        io::ErrorKind::PermissionDenied => "노트 접근 제한",
        _ => UNREADABLE,
    }
}

fn stamp(path: &Path, meta: fs::Metadata) -> Checked<Stamp> {
    if !meta.is_file() || meta.nlink() != 1 { return Err(OUTSIDE); }
    if meta.len() > LIMIT { return Err(UNREADABLE); }
    Ok(Stamp { path: path.to_owned(), device: meta.dev(), inode: meta.ino(),
        modified: meta.modified().map_err(io_notice)?, size: meta.len() })
}

fn open_note(task: &Value, row: &Value, home: &Path) -> Checked<(File, Stamp)> {
    let link = &row["note_path"];
    if link.is_null() { return Err("노트 미연결"); }
    let raw = link.as_str().ok_or(OUTSIDE)?;
    if raw.trim().is_empty() { return Err("연결 경로 공란"); }
    let folder = match row["classification"].as_str() {
        Some("work") => "Project/para/01.Projects",
        Some("personal") => "Project/personal/PARA/01.Projects",
        _ => return Err(OUTSIDE),
    };
    let path = Path::new(raw);
    if !home.is_absolute() || !path.starts_with(home.join(folder))
        || path.components().any(|c| c == Component::ParentDir)
        || !path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        || raw.chars().any(char::is_control) {
        return Err(OUTSIDE);
    }
    // Compare declarations only. Do not stat any other record's file.
    let normalized = raw.to_lowercase();
    if roots(task, 0).iter().any(|other| id(other) != id(row)
        && nonempty(&other["note_path"]).is_some_and(|s| Path::new(&s.to_lowercase()) == Path::new(&normalized))) {
        return Err("노트 중복 연결");
    }
    let base = home.canonicalize().map_err(io_notice)?;
    let mut target = base.clone();
    for part in path.strip_prefix(home).map_err(|_| OUTSIDE)?.components() {
        let Component::Normal(name) = part else { return Err(OUTSIDE); };
        target.push(name);
        if fs::symlink_metadata(&target).map_err(io_notice)?.is_symlink() { return Err(OUTSIDE); }
    }
    if !target.canonicalize().map_err(io_notice)?.starts_with(base.join(folder)) {
        return Err(OUTSIDE);
    }
    let before = stamp(&target, fs::symlink_metadata(&target).map_err(io_notice)?)?;
    let mut options = OpenOptions::new();
    options.read(true);
    // O_NOFOLLOW | O_NONBLOCK: do not follow a swapped leaf or block on a FIFO.
    #[cfg(target_os = "macos")]
    options.custom_flags(0x0100 | 0x0004);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    options.custom_flags(0o100000 | 0o4000);
    #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
    options.custom_flags(0o400000 | 0o4000);
    let file = options.open(&target).map_err(io_notice)?;
    if stamp(&target, file.metadata().map_err(io_notice)?)? != before
        || !target.canonicalize().map_err(io_notice)?.starts_with(base.join(folder)) {
        return Err(OUTSIDE);
    }
    Ok((file, before))
}

impl Cache {
    pub(super) fn new(home: PathBuf) -> Self {
        Self { home, selected: None, entries: HashMap::new(), error: Note::default() }
    }

    fn load(&mut self, task: &Value, key: i64, row: &Value) -> Checked<()> {
        // Reopen on every selection change, even on cache hits. A denied
        // reopen must reach select() so it can evict the previous body.
        let (file, current) = open_note(task, row, &self.home)?;
        if self.entries.get(&key).is_some_and(|(saved, _)| saved == &current) { return Ok(()); }
        let mut body = String::new();
        let read = (&file).take(LIMIT + 1).read_to_string(&mut body);
        #[cfg(test)]
        tests::BODY_READS.with(|reads| reads.borrow_mut().push(current.path.clone()));
        read.map_err(io_notice)?;
        if body.len() as u64 != current.size || body.contains('\0')
            || stamp(&current.path, file.metadata().map_err(io_notice)?)? != current {
            return Err(UNREADABLE);
        }
        let note = parse(body.trim_start_matches('\u{feff}'))?;
        self.entries.insert(key, (current, note));
        Ok(())
    }

    pub fn select(&mut self, task: &Value, row: Option<&Value>) -> &Note {
        let selected = row.and_then(id);
        if selected != self.selected {
            self.selected = selected;
            self.error = Note::default();
            if let (Some(key), Some(row)) = (selected, row) {
                if let Err(reason) = self.load(task, key, row) {
                    self.entries.remove(&key);
                    self.error.notice = Some(reason);
                }
            }
        }
        selected.and_then(|key| self.entries.get(&key)).map(|(_, note)| note).unwrap_or(&self.error)
    }
}

fn heading(text: &str) -> &'static str {
    let key: String = text.chars().filter(|c| c.is_alphabetic()).collect();
    match key.to_ascii_lowercase().as_str() {
        "개요" => "overview",
        "todo" | "할일" => "todo",
        "checklist" | "체크리스트" => "checks",
        "진행내역" | "진행기록" => "history",
        "이슈트래킹" | "이슈" => "issues",
        _ => "",
    }
}

fn parse(body: &str) -> Checked<Note> {
    if body.trim().is_empty() { return Err("노트 내용 없음"); }
    let mut note = Note::default();
    let mut section = "";
    let mut in_front = false;
    let mut fence = None;
    let mut known = false;
    let mut paragraph = String::new();
    let flush = |note: &mut Note, text: &mut String| {
        if !text.trim().is_empty() { note.overview.push(std::mem::take(text)); }
    };
    for (index, raw) in body.lines().enumerate() {
        let line = raw.trim();
        if index == 0 && line == "---" { in_front = true; continue; }
        if in_front {
            if matches!(line, "---" | "...") { in_front = false; }
            if let Some(value) = line.strip_prefix("status:") {
                note.status = Some(value.trim().trim_matches(['"', '\'']).to_owned());
            }
            continue;
        }
        if let Some(mark) = fence {
            if line.starts_with(mark) { fence = None; }
            continue;
        }
        if let Some(mark) = ["~~~", "\x60\x60\x60"].into_iter().find(|m| line.starts_with(*m)) {
            fence = Some(mark);
            continue;
        }
        if line.starts_with('#') && line.trim_start_matches('#').starts_with(' ') {
            flush(&mut note, &mut paragraph);
            section = heading(line);
            known |= !section.is_empty();
            continue;
        }
        if line.is_empty() || line == "---" {
            flush(&mut note, &mut paragraph);
            continue;
        }
        let item = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("+ "));
        let value = item.unwrap_or(line).trim();
        match section {
            "overview" => {
                if item.is_some() { flush(&mut note, &mut paragraph); }
                if !paragraph.is_empty() { paragraph.push('\n'); }
                paragraph.push_str(value);
            }
            "todo" | "checks" => {
                if let Some(open) = value.strip_prefix("[ ]") {
                    let entries = if section == "todo" { &mut note.todo } else { &mut note.checks };
                    if !open.trim().is_empty() { entries.push(open.trim().to_owned()); }
                }
            }
            "history" => note.history.push(value.to_owned()),
            "issues" => note.issues.push(value.to_owned()),
            _ => {}
        }
    }
    flush(&mut note, &mut paragraph);
    if !known || in_front || fence.is_some() { return Err(UNREADABLE); }
    let date = Regex::new(r"\b(\d{4})[-./](\d{2})[-./](\d{2})\b").unwrap();
    note.history.reverse();
    note.history.sort_by_cached_key(|entry| {
        std::cmp::Reverse(date.captures(entry).map(|c| format!("{}{}{}", &c[1], &c[2], &c[3])))
    });
    Ok(note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_list::{move_bar, popup_snapshot, render_bar, List};
    use serde_json::json;
    use std::cell::RefCell;
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    use std::time::{Duration, UNIX_EPOCH};

    // One event per actual bounded body read, including empty/invalid input.
    // No trace file, runtime switch, or global HOME override.
    thread_local! {
        pub(super) static BODY_READS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }

    fn expect_reads(expected: &[&Path]) {
        BODY_READS.with(|reads| {
            let actual = reads.take();
            assert_eq!(actual.iter().map(PathBuf::as_path).collect::<Vec<_>>().as_slice(), expected);
        });
    }

    struct Home(PathBuf);

    impl Home {
        fn new() -> Self {
            BODY_READS.with(|reads| reads.borrow_mut().clear());
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().canonicalize().unwrap()
                .join(format!("detail-{}-{stamp}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            let home = Self(path);
            for dir in ["Project/para/01.Projects", "Project/personal/PARA/01.Projects"] {
                fs::create_dir_all(home.0.join(dir)).unwrap();
            }
            home
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn task(rows: Value) -> Value {
        json!({"state":"observed","queue_api":{"api_ready":true,"api_version":"queue/v1"},
               "records":rows})
    }

    fn set_time(path: &Path, when: SystemTime) {
        OpenOptions::new().write(true).open(path).unwrap().set_modified(when).unwrap();
        assert_eq!(path.metadata().unwrap().modified().unwrap(), when);
    }

    #[test]
    fn detail_01_explicit_body_reads_and_reentry() {
        let home = Home::new();
        let work = home.0.join("Project/para/01.Projects/W.md");
        let personal = home.0.join("Project/personal/PARA/01.Projects/P.md");
        let child = work.with_file_name("child.md");
        fs::write(&work, "## 개요\nWORK_A").unwrap();
        fs::write(&personal, "## 개요\nPERSON").unwrap();
        fs::write(work.with_file_name("Root1.md"), "## 개요\nDECOY").unwrap();
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_time(&work, t);
        let raw = task(json!([
            {"id":1,"classification":"work","text":"Root1","request_data":{"note_path":work}},
            {"id":3,"classification":"work","parent_queue_id":1,"request_data":{"note_path":child}},
            {"id":2,"classification":"personal","request_data":{"note_path":personal}}
        ]));
        let mut list = List::default();
        for up in [false, false, true] {
            move_bar(&raw, &mut list, up, 9);
            render_bar(&mut vec![Vec::new(); 7], 120, &raw, &list).unwrap();
        }
        let snapshot = popup_snapshot(&raw);
        let rows = roots(&snapshot, 0);
        assert_eq!(rows.iter().filter_map(|r| id(r)).collect::<Vec<_>>(), [1, 2]);
        assert!(snapshot["records"][1]["note_path"].is_null());
        let mut cache = Cache::new(home.0.clone());
        expect_reads(&[]);
        let (w, p) = (Some(rows[0]), Some(rows[1]));
        assert_eq!(cache.select(&snapshot, w).overview, ["WORK_A"]);
        expect_reads(&[&work]);
        assert_eq!(cache.select(&snapshot, w).overview, ["WORK_A"]);
        expect_reads(&[]);
        assert_eq!(cache.select(&snapshot, p).overview, ["PERSON"]);
        expect_reads(&[&personal]);

        // Same inode and length, independent of the filesystem's atime policy.
        fs::write(&work, "## 개요\nWORK_B").unwrap();
        set_time(&work, t);
        assert_eq!(cache.select(&snapshot, w).overview, ["WORK_A"]);
        assert_eq!(cache.select(&snapshot, p).overview, ["PERSON"]);
        expect_reads(&[]);
        set_time(&work, t + Duration::from_secs(10));
        assert_eq!(cache.select(&snapshot, w).overview, ["WORK_B"]);
        expect_reads(&[&work]);

        cache.select(&snapshot, p);
        fs::set_permissions(&work, fs::Permissions::from_mode(0)).unwrap();
        let denied = cache.select(&snapshot, w);
        assert_eq!(denied.notice, Some("노트 접근 제한"));
        assert!(denied.overview.is_empty());
        assert!(!cache.entries.contains_key(&1));
        expect_reads(&[]);
        fs::set_permissions(&work, fs::Permissions::from_mode(0o600)).unwrap();
        cache.select(&snapshot, p);
        assert_eq!(cache.select(&snapshot, w).overview, ["WORK_B"]);
        expect_reads(&[&work]);
        drop(cache);
        let mut reopened = Cache::new(home.0.clone());
        assert_eq!(reopened.select(&snapshot, w).overview, ["WORK_B"]);
        expect_reads(&[&work]);
        assert!(!child.exists());
    }

    #[test]
    fn detail_02_denials_and_empty_body() {
        let home = Home::new();
        let dir = home.0.join("Project/para/01.Projects");
        let dup = dir.join("dup.md");
        let empty = dir.join("empty.md");
        let private = home.0.join("Project/personal/PARA/01.Projects/private.md");
        let escape = dir.join("escape.md");
        fs::write(&dup, "## 개요\nDUP").unwrap();
        fs::write(&private, "## 개요\nPRIVATE").unwrap();
        fs::write(&empty, "\u{feff} \n\t").unwrap();
        symlink(&private, &escape).unwrap();
        let cases = [
            (Value::Null, "노트 미연결"),
            (json!("  "), "연결 경로 공란"),
            (json!(dir.join("absent.md")), "연결 파일 없음"),
            (json!(dup), "노트 중복 연결"),
            (json!(dup), "노트 중복 연결"),
            (json!(private), "경로 범위 불일치"),
            (json!(escape), "경로 범위 불일치"),
            (json!(dir.join("../outside.md")), "경로 범위 불일치"),
            (json!(empty), "노트 내용 없음"),
        ];
        let rows = cases.iter().enumerate().map(|(i, (path, _))|
            json!({"id":i + 1,"classification":"work","request_data":{"note_path":path}})
        ).collect();
        let snapshot = popup_snapshot(&task(Value::Array(rows)));
        let mut cache = Cache::new(home.0.clone());
        for (i, (_, expected)) in cases.iter().enumerate() {
            let note = cache.select(&snapshot, Some(&snapshot["records"][i]));
            assert_eq!(note.notice, Some(*expected), "case {i}");
            assert!(note.overview.is_empty());
            if i + 1 == cases.len() { expect_reads(&[&empty]); } else { expect_reads(&[]); }
        }
    }
}
