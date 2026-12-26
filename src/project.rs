//! Finds the same project, open in VS Code or Cursor, on the other computer.
use crate::{dav, proto::Project};
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// A project's file:// address -> local path.
pub fn from_uri(uri: &str) -> Option<PathBuf> {
    let p = dav::decode(uri.strip_prefix("file://")?);
    // On Windows: file:///c%3A/Users/... -> c:/Users/...
    Some(PathBuf::from(if cfg!(windows) { p.trim_start_matches('/').to_string() } else { p }))
}

fn json(p: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
}

/// Folders open in the editor right now. `data` is its data folder.
fn open_folders(data: &Path) -> Vec<PathBuf> {
    let Some(v) = json(&data.join("User/globalStorage/storage.json")) else { return vec![] };
    let folders = v["backupWorkspaces"]["folders"].as_array().cloned().unwrap_or_default();
    folders.iter().filter_map(|f| from_uri(f["folderUri"].as_str()?)).collect()
}

/// Folders opened in the past, most recent first.
fn known_folders(data: &Path) -> Vec<PathBuf> {
    let Ok(dirs) = fs::read_dir(data.join("User/workspaceStorage")) else { return vec![] };
    let mut all: Vec<(SystemTime, PathBuf)> = dirs
        .flatten()
        .filter_map(|d| {
            let p = from_uri(json(&d.path().join("workspace.json"))?["folder"].as_str()?)?;
            Some((d.metadata().ok()?.modified().ok()?, p))
        })
        .collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.0));
    all.into_iter().map(|a| a.1).collect()
}

fn base(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Project shown in the window with this title.
pub fn identify(app: &str, data: &Path, title: &str, file: Option<&Path>) -> Option<Project> {
    let all = open_folders(data).into_iter().chain(known_folders(data));
    let dir = all.filter(|p| p.is_dir()).find(|p| {
        file.is_some_and(|f| f.starts_with(p)) || title.split(" — ").chain(title.split(" - ")).any(|t| t == base(p))
    })?;
    let rel = file.and_then(|f| f.strip_prefix(&dir).ok());
    Some(Project {
        app: app.into(),
        name: base(&dir),
        remote: git_remote(&dir),
        file: rel.map(|r| r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect()),
    })
}

/// Git "origin" address, the same for https and ssh.
fn git_remote(dir: &Path) -> Option<String> {
    let cfg = fs::read_to_string(dir.join(".git/config")).ok()?;
    let origin = cfg.split("[remote \"origin\"]").nth(1)?;
    let url = origin.lines().skip(1).take_while(|l| !l.trim_start().starts_with('[')).find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "url").then(|| v.trim().to_string())
    })?;
    let u = url.split_once("://").map_or(url.as_str(), |x| x.1);
    let u = u.rsplit_once('@').map_or(u, |x| x.1);
    Some(u.trim_end_matches('/').trim_end_matches(".git").replacen(':', "/", 1).to_lowercase())
}

pub fn find(p: &Project, datas: &[PathBuf], home: &Path) -> Option<PathBuf> {
    let known: Vec<_> = datas.iter().flat_map(|d| open_folders(d).into_iter().chain(known_folders(d))).collect();
    let mut found: Vec<PathBuf> = known.into_iter().filter(|d| d.is_dir()).collect();
    if let Some(d) = pick(p, &found) {
        return Some(d);
    }
    found.clear();
    for r in [
        "",
        "Desktop",
        "Documents",
        "Projects",
        "Progetti",
        "Developer",
        "dev",
        "code",
        "src",
        "repos",
        "source/repos",
        "GitHub",
        "Documents/GitHub",
    ] {
        scan(&home.join(r), if r.is_empty() { 1 } else { 2 }, &p.name, &mut found);
    }
    pick(p, &found)
}

/// Same repository, or same name if at least one of the two has no repository.
fn pick(p: &Project, dirs: &[PathBuf]) -> Option<PathBuf> {
    let same = |d: &&PathBuf| p.remote.is_some() && git_remote(d) == p.remote;
    let named = |d: &&PathBuf| base(d).eq_ignore_ascii_case(&p.name) && (p.remote.is_none() || git_remote(d).is_none());
    dirs.iter().find(same).or_else(|| dirs.iter().find(named)).cloned()
}

fn scan(dir: &Path, depth: u32, name: &str, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with('.') || matches!(n.as_str(), "node_modules" | "Library" | "AppData" | "target") {
            continue;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            if n.eq_ignore_ascii_case(name) || e.path().join(".git").exists() {
                out.push(e.path());
            }
            if depth > 1 {
                scan(&e.path(), depth - 1, name, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(dir: &Path, url: &str) {
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git/config"),
            format!("[core]\n\tbare = false\n[remote \"origin\"]\n\turl = {url}\n\tfetch = x\n[branch \"main\"]\n"),
        )
        .unwrap();
    }

    #[test]
    fn finds_the_project() {
        let t = std::env::temp_dir().join(format!("flingdesk-prog-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let (a, home) = (t.join("mac/My Site"), t.join("home"));
        repo(&a, "git@github.com:Someone/site.git");
        repo(&home.join("Desktop/work/site-clone"), "https://github.com/someone/site");
        repo(&home.join("Desktop/My Site"), "https://github.com/others/different");
        let data = t.join("Code");
        fs::create_dir_all(data.join("User/globalStorage")).unwrap();
        let abs = a.to_string_lossy().replace('\\', "/");
        let uri = format!("file:///{}", abs.trim_start_matches('/').replace(' ', "%20").replacen(':', "%3A", 1));
        let j = serde_json::json!({"backupWorkspaces": {"folders": [{"folderUri": uri}]}});
        fs::write(data.join("User/globalStorage/storage.json"), j.to_string()).unwrap();

        let p = identify("Code", &data, "index.html — My Site", Some(&a.join("css/a.css"))).unwrap();
        assert_eq!(p.remote.as_deref(), Some("github.com/someone/site"));
        assert_eq!(p.file, Some(vec!["css".into(), "a.css".into()]));
        // The same repository wins over the same name with a different repository.
        assert_eq!(find(&p, &[], &home), Some(home.join("Desktop/work/site-clone")));
        assert!(identify("Code", &data, "other — Nothing", None).is_none());
        fs::remove_dir_all(&t).unwrap();
    }
}
