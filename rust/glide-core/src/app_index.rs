//! Cached Windows application index with fuzzy matching across:
//! 1. Start Menu & Desktop shortcuts (`.lnk`, `.url`, `.appref-ms`)
//! 2. Windows Registry `App Paths` (HKCU & HKLM)
//! 3. Registered Store / UWP / MSIX apps (`AppModel\Repository\Packages` + `AppxManifest.xml`)
//! 4. Windows Registry `Uninstall` entries (`DisplayName` + `DisplayIcon` / `InstallLocation`)
//! 5. Executables on `%PATH%`
//!
//! Shell interpreters and dangerous tools remain excluded when `allow_all` is `false`.

use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppTarget {
    Exe(PathBuf),
    /// `.lnk`, `.url`, `.appref-ms`, or `shell:AppsFolder\<PFN>!<AppId>`.
    Shell(String),
}

#[derive(Debug, Clone)]
pub struct AppEntry {
    pub name: String,
    pub lower: String,
    pub compact: String,
    pub tokens: Vec<String>,
    pub target: AppTarget,
    /// Lower number = higher priority when scores tie.
    pub source_rank: u8,
}

impl AppEntry {
    pub fn new(name: String, target: AppTarget, source_rank: u8) -> Self {
        let lower = name.trim().to_lowercase();
        let compact = norm_alnum(&lower);
        let tokens = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();
        Self {
            name: name.trim().to_string(),
            lower,
            compact,
            tokens,
            target,
            source_rank,
        }
    }
}

pub fn norm_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_noisy_label(lower: &str) -> bool {
    lower.contains("uninstall")
        || lower.contains("avinstallera")
        || lower.contains("readme")
        || lower.contains("manual")
        || lower.contains("documentation")
        || lower.contains("crashpad")
        || lower.contains("updater")
        || lower == "help"
        || lower.ends_with(" help")
        || lower.ends_with(" hjälp")
}

/// Bounded Damerau-Levenshtein distance (returns `None` if distance exceeds `max_dist`).
pub fn bounded_edit_distance(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let n = ac.len();
    let m = bc.len();
    if n.abs_diff(m) > max_dist {
        return None;
    }
    if n == 0 {
        return (m <= max_dist).then_some(m);
    }
    if m == 0 {
        return (n <= max_dist).then_some(n);
    }

    let mut prev2 = vec![0usize; m + 1];
    let mut prev1: Vec<usize> = (0..=m).collect();
    let mut curr = vec![0usize; m + 1];

    for i in 1..=n {
        curr[0] = i;
        let mut row_min = curr[0];
        for j in 1..=m {
            let cost = usize::from(ac[i - 1] != bc[j - 1]);
            let mut val = (prev1[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && ac[i - 1] == bc[j - 2] && ac[i - 2] == bc[j - 1] {
                val = val.min(prev2[j - 2] + 1);
            }
            curr[j] = val;
            if val < row_min {
                row_min = val;
            }
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }
    let dist = prev1[m];
    (dist <= max_dist).then_some(dist)
}

/// Score how well `entry` matches a query (`None` if not a match or blocked).
pub fn score_entry(query_lower: &str, query_compact: &str, entry: &AppEntry) -> Option<i32> {
    if query_compact.is_empty() || entry.compact.is_empty() {
        return None;
    }
    let source_bonus = (6 - entry.source_rank.min(5)) as i32 * 5;
    let noisy_penalty = if is_noisy_label(&entry.lower) { 250 } else { 0 };
    let len_diff = entry.compact.chars().count().saturating_sub(query_compact.chars().count()) as i32;

    if entry.lower == query_lower || entry.compact == query_compact {
        return Some(1000 + source_bonus - noisy_penalty);
    }
    if entry.lower.starts_with(query_lower) || entry.compact.starts_with(query_compact) {
        return Some(880 + source_bonus - len_diff.min(60) - noisy_penalty);
    }
    if entry.tokens.iter().any(|t| t == query_lower) {
        return Some(800 + source_bonus - len_diff.min(80) - noisy_penalty);
    }
    if query_compact.len() >= 3 && entry.compact.contains(query_compact) {
        return Some(650 + source_bonus - len_diff.min(100) - noisy_penalty);
    }

    // Fuzzy match for typos & Whisper transcription slips (e.g. "sportify", "visal studio")
    let q_len = query_compact.chars().count();
    let max_dist = if q_len >= 7 {
        2
    } else if q_len >= 4 {
        1
    } else {
        return None;
    };

    if let Some(d) = bounded_edit_distance(query_compact, &entry.compact, max_dist) {
        return Some(560 - (d as i32 * 70) + source_bonus - noisy_penalty);
    }
    if let Some(best_tok_d) = entry
        .tokens
        .iter()
        .filter(|t| t.chars().count() >= 4)
        .filter_map(|t| bounded_edit_distance(query_compact, t, max_dist))
        .min()
    {
        return Some(500 - (best_tok_d as i32 * 70) + source_bonus - noisy_penalty);
    }

    None
}

fn entry_allowed(entry: &AppEntry, allow_all: bool) -> bool {
    if allow_all {
        return true;
    }
    if !crate::commands::is_safe_app_name(&entry.name) {
        return false;
    }
    if let AppTarget::Exe(ref p) = entry.target {
        if let Some(stem) = p.file_name().and_then(|s| s.to_str()) {
            if !crate::commands::is_safe_app_name(stem) {
                return false;
            }
        }
    }
    true
}

#[derive(Debug, Clone, Default)]
pub struct AppIndex {
    pub entries: Vec<AppEntry>,
}

impl AppIndex {
    pub fn find_best(&self, query: &str, allow_all: bool) -> Option<&AppEntry> {
        self.search(query, allow_all, 1).into_iter().next()
    }

    pub fn search(&self, query: &str, allow_all: bool, limit: usize) -> Vec<&AppEntry> {
        let q_lower = query.trim().to_lowercase();
        let q_compact = norm_alnum(&q_lower);
        if q_compact.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut scored: Vec<(i32, &AppEntry)> = self
            .entries
            .iter()
            .filter(|e| entry_allowed(e, allow_all))
            .filter_map(|e| score_entry(&q_lower, &q_compact, e).map(|s| (s, e)))
            .filter(|(s, _)| *s >= 300)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.len().cmp(&b.1.name.len())));

        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for (_, e) in scored {
            if seen.insert(&e.compact) {
                out.push(e);
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    #[cfg(windows)]
    pub fn build_windows() -> Self {
        let mut entries = Vec::new();
        collect_shortcuts(&mut entries);
        collect_app_paths(&mut entries);
        collect_appx_packages(&mut entries);
        collect_uninstall_entries(&mut entries);
        collect_path_exes(&mut entries);
        Self { entries }
    }
}

const INDEX_TTL: Duration = Duration::from_secs(600);

fn index_cache() -> &'static RwLock<Option<(Instant, AppIndex)>> {
    static CACHE: OnceLock<RwLock<Option<(Instant, AppIndex)>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

#[cfg(windows)]
pub fn warm_app_index() {
    let idx = AppIndex::build_windows();
    if let Ok(mut guard) = index_cache().write() {
        *guard = Some((Instant::now(), idx));
    }
}

/// The app in a list that may be out of date. Only a name that is exactly right
/// counts, or something installed since then could be mistaken for another app.
fn in_old_list(index: &AppIndex, query: &str, allow_all: bool) -> Option<AppEntry> {
    let name = norm_alnum(query);
    index.find_best(query, allow_all).filter(|e| !name.is_empty() && e.compact == name).cloned()
}

/// Make a new list while the old one is still used. One at a time.
#[cfg(windows)]
fn renew_in_background() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    if !BUSY.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
            warm_app_index();
            BUSY.store(false, Ordering::SeqCst);
        });
    }
}

#[cfg(windows)]
pub fn find_app(query: &str, allow_all: bool) -> Option<AppEntry> {
    let need_build = match index_cache().read() {
        Ok(g) => match g.as_ref() {
            Some((t, index)) if t.elapsed() >= INDEX_TTL => {
                if let Some(app) = in_old_list(index, query, allow_all) {
                    renew_in_background();
                    return Some(app);
                }
                true
            }
            list => list.is_none(),
        },
        Err(_) => true,
    };
    if need_build {
        warm_app_index();
    }
    let guard = index_cache().read().ok()?;
    let (_, idx) = guard.as_ref()?;
    idx.find_best(query, allow_all).cloned()
}

/// True when an app has exactly this name. Never waits for the list of apps.
pub fn is_installed(name: &str) -> bool {
    let compact = norm_alnum(name);
    index_cache().read().is_ok_and(|cache| {
        cache
            .as_ref()
            .is_some_and(|(_, index)| index.entries.iter().any(|e| e.compact == compact))
    })
}

#[cfg(windows)]
pub fn suggest_apps(query: &str, allow_all: bool, limit: usize) -> Vec<String> {
    let need_build = match index_cache().read() {
        Ok(g) => g.as_ref().is_none_or(|(t, _)| t.elapsed() >= INDEX_TTL),
        Err(_) => true,
    };
    if need_build {
        warm_app_index();
    }
    let Ok(guard) = index_cache().read() else {
        return Vec::new();
    };
    let Some((_, idx)) = guard.as_ref() else {
        return Vec::new();
    };
    idx.search(query, allow_all, limit)
        .into_iter()
        .map(|e| e.name.clone())
        .collect()
}

#[cfg(windows)]
pub fn cached_app_count() -> usize {
    index_cache()
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|(_, i)| i.entries.len()))
        .unwrap_or(0)
}

// ============================================================================
// Windows App Index Collectors (pure Win32 Registry + FS + AppxManifest XML)
// ============================================================================

#[cfg(windows)]
fn collect_shortcuts(out: &mut Vec<AppEntry>) {
    let mut roots = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        roots.push(PathBuf::from(progdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        roots.push(PathBuf::from(home).join("Desktop"));
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        roots.push(PathBuf::from(public).join("Desktop"));
    }
    for r in roots {
        walk_shortcut_dir(&r, 5, out);
    }
}

#[cfg(windows)]
fn walk_shortcut_dir(dir: &std::path::Path, depth: usize, out: &mut Vec<AppEntry>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk_shortcut_dir(&p, depth - 1, out);
            continue;
        }
        let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let rank = if ext.eq_ignore_ascii_case("lnk") {
            0
        } else if ext.eq_ignore_ascii_case("url") || ext.eq_ignore_ascii_case("appref-ms") {
            4
        } else {
            continue;
        };
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            let trimmed = stem.trim();
            if !trimmed.is_empty() && !is_noisy_label(&trimmed.to_lowercase()) {
                out.push(AppEntry::new(
                    trimmed.to_string(),
                    AppTarget::Shell(p.to_string_lossy().to_string()),
                    rank,
                ));
            }
        }
    }
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn enum_subkeys(root: windows_sys::Win32::System::Registry::HKEY, subkey: &str) -> Vec<String> {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, KEY_READ};
    let mut out = Vec::new();
    let wsub = to_wide(subkey);
    unsafe {
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(root, wsub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return out;
        }
        let mut idx = 0u32;
        let mut name = vec![0u16; 512];
        loop {
            let mut len = name.len() as u32;
            let rc = RegEnumKeyExW(
                hkey,
                idx,
                name.as_mut_ptr(),
                &mut len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if rc != 0 {
                break;
            }
            if len > 0 {
                out.push(String::from_utf16_lossy(&name[..len as usize]));
            }
            idx += 1;
        }
        RegCloseKey(hkey);
    }
    out
}

#[cfg(windows)]
fn read_reg_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, KEY_READ,
    };
    let wsub = to_wide(subkey);
    let wval = to_wide(value_name);
    unsafe {
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(root, wsub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut ty = 0u32;
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let rc = RegQueryValueExW(
            hkey,
            wval.as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            buf.as_mut_ptr() as *mut u8,
            &mut bytes,
        );
        RegCloseKey(hkey);
        if rc != 0 || bytes < 2 {
            return None;
        }
        let units = (bytes as usize / 2).min(buf.len());
        let len = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(windows)]
fn collect_app_paths(out: &mut Vec<AppEntry>) {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for sub in enum_subkeys(root, KEY) {
            let full = format!("{KEY}\\{sub}");
            let Some(raw) = read_reg_string(root, &full, "") else {
                continue;
            };
            let cleaned = raw.trim_matches('"').to_string();
            let p = PathBuf::from(&cleaned);
            if p.is_file() {
                let stem = sub
                    .strip_suffix(".exe")
                    .or_else(|| sub.strip_suffix(".EXE"))
                    .unwrap_or(&sub);
                out.push(AppEntry::new(stem.to_string(), AppTarget::Exe(p), 1));
            }
        }
    }
}

#[cfg(windows)]
fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let idx = tag.find(&needle)?;
    let rest = &tag[idx + needle.len()..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

#[cfg(windows)]
fn package_family_from_full(full_name: &str) -> Option<String> {
    let parts: Vec<&str> = full_name.split('_').collect();
    if parts.len() < 5 {
        return None;
    }
    let name = parts[0];
    let pub_id = parts[parts.len() - 1];
    if name.is_empty() || pub_id.is_empty() {
        return None;
    }
    Some(format!("{name}_{pub_id}"))
}

#[cfg(windows)]
fn collect_appx_packages(out: &mut Vec<AppEntry>) {
    use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
    const PKGS: &str =
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    for full_name in enum_subkeys(HKEY_CURRENT_USER, PKGS) {
        let Some(family) = package_family_from_full(&full_name) else {
            continue;
        };
        let key = format!("{PKGS}\\{full_name}");
        let Some(root_folder) = read_reg_string(HKEY_CURRENT_USER, &key, "PackageRootFolder") else {
            continue;
        };
        let manifest_path = PathBuf::from(&root_folder).join("AppxManifest.xml");
        let Ok(xml) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };

        // Parse <Application Id="..."> blocks and their <uap:VisualElements DisplayName="...">
        let mut search_from = 0usize;
        while let Some(rel) = xml[search_from..].find("<Application ") {
            let start = search_from + rel;
            let end_tag = xml[start..].find('>').map(|o| start + o + 1).unwrap_or(xml.len());
            let app_tag = &xml[start..end_tag];
            let block_end = xml[start..]
                .find("</Application>")
                .map(|o| start + o)
                .unwrap_or(end_tag);
            let block = &xml[start..block_end];
            search_from = block_end.saturating_add(1);

            let Some(app_id) = extract_xml_attr(app_tag, "Id") else {
                continue;
            };
            // Skip hidden framework / background apps
            if let Some(vis_idx) = block.find("VisualElements ") {
                let vis_end = block[vis_idx..]
                    .find('>')
                    .map(|o| vis_idx + o + 1)
                    .unwrap_or(block.len());
                let vis_tag = &block[vis_idx..vis_end];
                if extract_xml_attr(vis_tag, "AppListEntry") == Some("none") {
                    continue;
                }
                let raw_name = extract_xml_attr(vis_tag, "DisplayName").unwrap_or("");
                let pkg_display = family
                    .split('_')
                    .next()
                    .unwrap_or("")
                    .rsplit('.')
                    .next()
                    .unwrap_or("");
                let display_name = if !raw_name.is_empty() && !raw_name.starts_with("ms-resource:")
                {
                    raw_name.to_string()
                } else if !pkg_display.is_empty() {
                    pkg_display.to_string()
                } else {
                    continue;
                };
                if display_name.is_empty() || is_noisy_label(&display_name.to_lowercase()) {
                    continue;
                }
                let target = AppTarget::Shell(format!("shell:AppsFolder\\{family}!{app_id}"));
                out.push(AppEntry::new(display_name, target, 2));
                // Also register short package segment if different (e.g. "Canva.Affinity" -> "Affinity")
                if !pkg_display.is_empty()
                    && !pkg_display.eq_ignore_ascii_case(raw_name)
                    && raw_name.contains(' ')
                {
                    out.push(AppEntry::new(
                        pkg_display.to_string(),
                        AppTarget::Shell(format!("shell:AppsFolder\\{family}!{app_id}")),
                        2,
                    ));
                }
            }
        }
    }
}

#[cfg(windows)]
fn parse_display_icon_exe(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let no_idx = if let Some((left, _)) = trimmed.rsplit_once(',') {
        left.trim()
    } else {
        trimmed
    };
    let clean = no_idx.trim_matches('"');
    let p = PathBuf::from(clean);
    let is_exe = p
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe || !p.is_file() {
        return None;
    }
    let fname = p.file_name()?.to_string_lossy().to_lowercase();
    if fname.contains("unins") || fname == "msiexec.exe" || fname.contains("setup") {
        return None;
    }
    Some(p)
}

#[cfg(windows)]
fn collect_uninstall_entries(out: &mut Vec<AppEntry>) {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let roots = [
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ];
    for (root, base) in roots {
        for sub in enum_subkeys(root, base) {
            let key = format!("{base}\\{sub}");
            let Some(name) = read_reg_string(root, &key, "DisplayName") else {
                continue;
            };
            let lower = name.to_lowercase();
            if is_noisy_label(&lower) || lower.contains("redistributable") || lower.contains("runtime")
            {
                continue;
            }
            if let Some(icon) = read_reg_string(root, &key, "DisplayIcon") {
                if let Some(exe) = parse_display_icon_exe(&icon) {
                    out.push(AppEntry::new(name, AppTarget::Exe(exe), 3));
                    continue;
                }
            }
            if let Some(loc) = read_reg_string(root, &key, "InstallLocation") {
                let dir = PathBuf::from(loc.trim_matches('"'));
                if dir.is_dir() {
                    let target_compact = norm_alnum(&lower);
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for e in rd.flatten() {
                            let p = e.path();
                            if p.extension().is_some_and(|ex| ex.eq_ignore_ascii_case("exe")) {
                                if let Some(st) = p.file_stem().and_then(|s| s.to_str()) {
                                    let sl = st.to_lowercase();
                                    let sc = norm_alnum(&sl);
                                    if !sl.contains("unins")
                                        && !sc.is_empty()
                                        && (target_compact.contains(&sc)
                                            || sc.contains(&target_compact))
                                    {
                                        out.push(AppEntry::new(name.clone(), AppTarget::Exe(p), 3));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
fn collect_path_exes(out: &mut Vec<AppEntry>) {
    let Some(path_os) = std::env::var_os("PATH") else {
        return;
    };
    let mut seen_dirs = std::collections::HashSet::new();
    for dir in std::env::split_paths(&path_os) {
        let key = dir.to_string_lossy().to_lowercase();
        if !seen_dirs.insert(key) || !dir.is_dir() {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|ex| ex.eq_ignore_ascii_case("exe")) {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    out.push(AppEntry::new(stem.to_string(), AppTarget::Exe(p), 5));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_list_only_counts_for_an_exact_name() {
        let app = |name: &str| AppEntry::new(name.into(), AppTarget::Shell(name.into()), 0);
        let old = AppIndex { entries: vec![app("Paint 3D"), app("Google Chrome")] };
        assert_eq!(in_old_list(&old, "google chrome", false).unwrap().name, "Google Chrome");
        // Paint may have been installed since the list was made.
        assert!(old.find_best("paint", false).is_some());
        assert!(in_old_list(&old, "paint", false).is_none());
        assert!(in_old_list(&old, "", false).is_none());
    }

    #[test]
    fn fuzzy_and_priority_matching_handles_typos_and_prefixes() {
        let idx = AppIndex {
            entries: vec![
                AppEntry::new(
                    "Spotify".into(),
                    AppTarget::Shell("spotify:".into()),
                    0,
                ),
                AppEntry::new(
                    "Visual Studio Code".into(),
                    AppTarget::Exe(PathBuf::from("Code.exe")),
                    0,
                ),
                AppEntry::new(
                    "Adobe Photoshop 2026".into(),
                    AppTarget::Exe(PathBuf::from("Photoshop.exe")),
                    1,
                ),
                AppEntry::new(
                    "Uninstall Spotify".into(),
                    AppTarget::Exe(PathBuf::from("uninstall.exe")),
                    0,
                ),
                AppEntry::new(
                    "Windows PowerShell".into(),
                    AppTarget::Exe(PathBuf::from("powershell.exe")),
                    1,
                ),
            ],
        };

        // Exact & typo matching
        assert_eq!(idx.find_best("spotify", false).unwrap().name, "Spotify");
        assert_eq!(idx.find_best("sportify", false).unwrap().name, "Spotify");
        assert_eq!(
            idx.find_best("photoshop", false).unwrap().name,
            "Adobe Photoshop 2026"
        );
        assert_eq!(
            idx.find_best("photosop", false).unwrap().name,
            "Adobe Photoshop 2026"
        );
        // Shell blocked when allow_all = false, allowed when allow_all = true
        assert!(idx.find_best("powershell", false).is_none());
        assert_eq!(
            idx.find_best("powershell", true).unwrap().name,
            "Windows PowerShell"
        );
    }

    #[test]
    fn bounded_edit_distance_catches_transposition() {
        assert_eq!(bounded_edit_distance("chrome", "chorme", 1), Some(1));
        assert_eq!(bounded_edit_distance("discord", "disocrd", 2), Some(1));
        assert_eq!(bounded_edit_distance("chrome", "notepad", 2), None);
    }
}
