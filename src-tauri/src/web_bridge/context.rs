use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    fmt::Write,
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::gateway::{
    IGNORED_TREE_DIRS, LIMIT, has_valid_segments, is_secret_path, outline_entries, run_command,
    valid_dir_arg, valid_text,
};
use crate::filesystem::service::{FilesystemError, FilesystemService};

const MAX_SCAN: usize = 25_000;
const MAX_FILE_COUNT: usize = 4_000;
const MAX_ESTIMATED_TOKENS: usize = 800_000;

pub(super) struct Workspace {
    pub(super) fs: FilesystemService,
    pub(super) root: PathBuf,
    pub(super) preset_names: Vec<String>,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) bridge_stopped: Option<Arc<AtomicBool>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Options {
    scope: Scope,
    density: Density,
    subdirectory: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Scope {
    Workspace,
    Directory,
    GitChanges,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Density {
    Full,
    Outline,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bundle {
    markdown: String,
    summary: String,
    file_count: usize,
    char_count: usize,
    estimated_tokens: usize,
    skipped_files: usize,
    truncated: bool,
    details: ExportDetails,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportDetails {
    ignored_directories: BTreeSet<String>,
    ignored_files: usize,
    sensitive_files: usize,
    sensitive_directories: usize,
    oversized_files: usize,
    non_text_files: usize,
    unavailable_files: usize,
    unavailable_directories: usize,
    shortened_outlines: usize,
    scan_limit: bool,
    file_limit: bool,
    token_limit: bool,
}

impl ExportDetails {
    fn allow(&mut self, path: &str, is_directory: bool) -> bool {
        if is_secret_path(path) {
            self.sensitive_files += usize::from(!is_directory);
            self.sensitive_directories += usize::from(is_directory);
            return false;
        }
        if let Some(name) = ignored_directory_name(path) {
            self.ignored_directories.insert(name.to_owned());
            self.ignored_files += usize::from(!is_directory);
            return false;
        }
        if !has_valid_segments(path) {
            self.unavailable_files += usize::from(!is_directory);
            self.unavailable_directories += usize::from(is_directory);
            return false;
        }
        true
    }
}

impl Workspace {
    pub(super) fn bundle(&self, options: Options) -> Result<Bundle, String> {
        let mut details = ExportDetails::default();
        let paths = match options.scope {
            Scope::Workspace => self.collect_paths(".", &mut details)?,
            Scope::Directory => {
                let folder = options.subdirectory.as_deref().unwrap_or("").trim();
                let folder = valid_dir_arg(Some(folder))
                    .filter(|folder| *folder != "." && allowed_path(folder))
                    .ok_or("请输入工作目录内有效的相对子目录")?;
                self.collect_paths(folder, &mut details)?
            }
            Scope::GitChanges => self.changed_paths()?,
        };
        let summary = self.summary();
        let mut markdown = format!("# 工作区上下文\n\n{summary}\n");
        let mut file_count = 0;
        let mut estimated_tokens = estimate_tokens(&markdown);
        let mut index = String::new();
        let mut previous_dirs = Vec::<String>::new();

        for path in paths {
            self.check_cancelled()?;
            if file_count >= MAX_FILE_COUNT {
                details.file_limit = true;
                break;
            }
            if !details.allow(&path, false) {
                continue;
            }
            let bytes = match self.fs.read_bytes_bounded(&path, LIMIT) {
                Ok(bytes) => bytes,
                Err(FilesystemError::LimitExceeded) => {
                    details.oversized_files += 1;
                    continue;
                }
                Err(_) => {
                    details.unavailable_files += 1;
                    continue;
                }
            };
            let Some(text) = String::from_utf8(bytes)
                .ok()
                .filter(|text| valid_text(text))
            else {
                details.non_text_files += 1;
                continue;
            };
            if contains_private_key(&text) {
                details.sensitive_files += 1;
                continue;
            }
            let mut block = format!("\n## {path}\n\n");
            let mut tree_entry = String::new();
            let mut next_dirs = Vec::new();
            let mut shortened = false;
            match options.density {
                Density::Full => {
                    for (i, line) in text.lines().enumerate() {
                        let _ = writeln!(block, "    {:>5} | {line}", i + 1);
                    }
                }
                Density::Outline => {
                    let (entries, partial) = outline_entries(&path, &text);
                    if entries.is_empty() {
                        block.push_str("（无可识别符号）\n");
                    }
                    for entry in entries {
                        let _ = writeln!(
                            block,
                            "    {} | {} | {}",
                            entry["line"],
                            entry["kind"].as_str().unwrap_or_default(),
                            entry["text"].as_str().unwrap_or_default()
                        );
                    }
                    if partial {
                        shortened = true;
                        block.push_str("\n（其余符号已省略）\n");
                    }
                    let mut parts = path.split('/').collect::<Vec<_>>();
                    let file = parts.pop().unwrap_or_default();
                    let shared = previous_dirs
                        .iter()
                        .zip(&parts)
                        .take_while(|(a, b)| a.as_str() == **b)
                        .count();
                    for (depth, dir) in parts.iter().enumerate().skip(shared) {
                        let _ = writeln!(tree_entry, "{}{dir}/", "  ".repeat(depth + 2));
                    }
                    let _ = writeln!(tree_entry, "{}{file}", "  ".repeat(parts.len() + 2));
                    next_dirs = parts.into_iter().map(str::to_owned).collect();
                }
            }
            let cost = estimate_tokens(&block) + estimate_tokens(&tree_entry);
            if estimated_tokens + cost > MAX_ESTIMATED_TOKENS {
                details.token_limit = true;
                break;
            }
            estimated_tokens += cost;
            index.push_str(&tree_entry);
            previous_dirs = next_dirs;
            markdown.push_str(&block);
            file_count += 1;
            details.shortened_outlines += usize::from(shortened);
        }
        if !index.is_empty() {
            let position = "# 工作区上下文\n\n".len() + summary.len() + 1;
            markdown.insert_str(position, &format!("\n## 目录树\n\n{index}"));
        }
        let truncated = details.scan_limit
            || details.file_limit
            || details.token_limit
            || details.unavailable_directories > 0;
        if truncated {
            markdown.push_str("\n> 部分文件未导出，原因请查看应用中的打包结果。\n");
        }
        self.check_cancelled()?;
        Ok(Bundle {
            char_count: markdown.chars().count(),
            estimated_tokens: estimate_tokens(&markdown),
            markdown,
            summary,
            file_count,
            skipped_files: details.ignored_files
                + details.sensitive_files
                + details.oversized_files
                + details.non_text_files
                + details.unavailable_files,
            truncated,
            details,
        })
    }

    pub(super) fn summary(&self) -> String {
        let name = self
            .root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("工作区");
        let manifests = [
            ("package.json", "JavaScript / TypeScript"),
            ("Cargo.toml", "Rust"),
            ("src-tauri/Cargo.toml", "Rust / Tauri"),
            ("pyproject.toml", "Python"),
            ("requirements.txt", "Python"),
            ("go.mod", "Go"),
            ("pom.xml", "Java"),
            ("Gemfile", "Ruby"),
            ("CMakeLists.txt", "C / C++"),
        ];
        let stacks: BTreeSet<&str> = manifests
            .into_iter()
            .filter_map(|(path, stack)| self.fs.stat(path, false, 1, 1).ok().map(|_| stack))
            .collect();
        let stacks = if stacks.is_empty() {
            "请按项目文件确认".to_owned()
        } else {
            stacks.into_iter().collect::<Vec<_>>().join("、")
        };
        let presets = if self.preset_names.is_empty() {
            "未配置".to_owned()
        } else {
            self.preset_names.join("、")
        };
        format!(
            "工作目录：{name}\n技术栈：{stacks}\n可用预设名称：{presets}\n使用工作区相对路径。运行测试前先确认预设名称，写入遵循桌面端当前权限模式。\n"
        )
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self
                .bridge_stopped
                .as_ref()
                .is_some_and(|stop| stop.load(Ordering::Acquire))
    }

    fn check_cancelled(&self) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("工作目录已切换或桥接已停止，请重新打包".into());
        }
        Ok(())
    }

    fn collect_paths(
        &self,
        start: &str,
        details: &mut ExportDetails,
    ) -> Result<BTreeSet<String>, String> {
        let mut pending = VecDeque::from([start.to_owned()]);
        let mut paths = BTreeSet::new();
        let mut scanned = 0;
        while let Some(dir) = pending.pop_front() {
            self.check_cancelled()?;
            if scanned >= MAX_SCAN {
                details.scan_limit = true;
                break;
            }
            let entries = match self.fs.list(&dir, false, 1, MAX_SCAN - scanned) {
                Ok(entries) => entries,
                Err(_) if dir == start => return Err("无法读取选定目录".into()),
                Err(_) => {
                    details.unavailable_directories += 1;
                    continue;
                }
            };
            scanned += entries.scanned_entries;
            details.scan_limit |= entries.truncated;
            for entry in entries.entries {
                let path = entry.path.trim_start_matches("./");
                if !details.allow(path, entry.kind == "directory") {
                    continue;
                }
                match entry.kind {
                    "directory" => pending.push_back(path.to_owned()),
                    "file" => {
                        paths.insert(path.to_owned());
                    }
                    _ => {}
                }
            }
        }
        Ok(paths)
    }

    fn changed_paths(&self) -> Result<BTreeSet<String>, String> {
        let prefix = self.git(&["rev-parse", "--show-prefix"])?;
        let status = self.git(&[
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--renames",
            "--",
            ".",
        ])?;
        Ok(parse_git_paths(
            &status,
            prefix.trim_end_matches(['\r', '\n']),
        ))
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let mut command = Command::new("git");
        command.args(args);
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OPTIONAL_LOCKS",
        ] {
            command.env_remove(key);
        }
        let result = run_command(
            command,
            &self.root,
            Duration::from_secs(15),
            1024 * 1024,
            4096,
            &|| self.is_cancelled(),
        )
        .map_err(|_| "无法运行 Git，请确认已安装 Git".to_owned())?;
        self.check_cancelled()?;
        if !result.success() || result.truncated {
            return Err(
                "无法取得完整的 Git 改动清单，请确认当前目录在可访问的 Git 工作区内".into(),
            );
        }
        Ok(result.stdout)
    }
}

pub(super) fn save_markdown(markdown: &str, owner: usize) -> Result<bool, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetSaveFileNameW, OFN_EXPLORER, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    if markdown.is_empty() || markdown.len() > 4 * 1024 * 1024 {
        return Err("没有可保存的上下文，或内容超过大小上限".into());
    }
    let mut path = [0u16; 1024];
    for (slot, code) in path.iter_mut().zip("geminibridge-context.md".encode_utf16()) {
        *slot = code;
    }
    let filter: Vec<u16> = "Markdown (*.md)\0*.md\0\0".encode_utf16().collect();
    let extension = [b'm' as u16, b'd' as u16, 0];
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner as _,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrDefExt: extension.as_ptr(),
        Flags: OFN_NOCHANGEDIR | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_EXPLORER,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        let error = unsafe { CommDlgExtendedError() };
        return if error == 0 {
            Ok(false)
        } else {
            Err(format!("无法打开保存对话框（{error}）"))
        };
    }
    let end = path
        .iter()
        .position(|&value| value == 0)
        .unwrap_or(path.len());
    let target = PathBuf::from(std::ffi::OsString::from_wide(&path[..end]));
    if !target
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Err("请选择 .md 文件".into());
    }
    use std::io::Write as _;
    let temporary =
        target.with_file_name(crate::security::random_prefixed_id(".geminibridge-context-"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("无法创建上下文文件：{error}"))?;
    let written = file.write_all(markdown.as_bytes());
    drop(file);
    if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, &target)) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("无法保存上下文：{error}"));
    }
    Ok(true)
}

fn parse_git_paths(status: &str, prefix: &str) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    let mut records = status.split_terminator('\0');
    while let Some(record) = records.next() {
        let Some(flags) = record.get(..2) else {
            continue;
        };
        if flags.contains(['R', 'C']) {
            records.next();
        }
        if flags == "!!" || flags.ends_with('D') || flags == "D " {
            continue;
        }
        if let Some(path) = record.get(3..).and_then(|path| path.strip_prefix(prefix))
            && !path.is_empty()
        {
            paths.insert(path.to_owned());
        }
    }
    paths
}

fn allowed_path(path: &str) -> bool {
    has_valid_segments(path) && !is_secret_path(path) && ignored_directory_name(path).is_none()
}

fn ignored_directory_name(path: &str) -> Option<&'static str> {
    path.split('/').find_map(|segment| {
        IGNORED_TREE_DIRS
            .iter()
            .copied()
            .find(|dir| segment.eq_ignore_ascii_case(dir))
    })
}

fn contains_private_key(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        line.starts_with("-----BEGIN ") && line.ends_with("PRIVATE KEY-----")
    })
}

fn estimate_tokens(text: &str) -> usize {
    let ascii = text.bytes().filter(u8::is_ascii).count();
    ascii.div_ceil(4) + text.len().saturating_sub(ascii).div_ceil(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_paths_keep_rename_destination_and_untracked_but_skip_deleted_and_other_folders() {
        let status =
            "R  app/new name.rs\0app/old.rs\0?? app/new.rs\0 D app/deleted.rs\0?? outside.rs\0";
        assert_eq!(
            parse_git_paths(status, "app/"),
            ["new name.rs".into(), "new.rs".into()].into()
        );
    }

    #[test]
    fn bundles_numbered_text_and_outline_without_scanning_dependency_contents() {
        let root =
            std::env::temp_dir().join(crate::security::random_prefixed_id("lb-context-test-"));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn demo() {}\n").unwrap();
        std::fs::write(root.join("src/raw.bin"), [0u8, 42]).unwrap();
        std::fs::write(root.join("src/huge.txt"), vec![b'x'; LIMIT + 1]).unwrap();
        std::fs::write(root.join(".env"), "SECRET=test-only").unwrap();
        std::fs::write(root.join("node_modules/file.js"), "ignored_dependency").unwrap();
        let workspace = Workspace {
            fs: FilesystemService::active_workspace(&root).unwrap(),
            root: root.clone(),
            preset_names: vec!["test".into()],
            cancelled: Arc::new(AtomicBool::new(false)),
            bridge_stopped: None,
        };
        let full = workspace
            .bundle(Options {
                scope: Scope::Workspace,
                density: Density::Full,
                subdirectory: None,
            })
            .unwrap();
        let outline = workspace
            .bundle(Options {
                scope: Scope::Directory,
                density: Density::Outline,
                subdirectory: Some("src".into()),
            })
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(full.file_count, 1);
        assert_eq!(full.details.oversized_files, 1);
        assert_eq!(full.details.non_text_files, 1);
        assert_eq!(full.details.sensitive_files, 1);
        assert!(full.details.ignored_directories.contains("node_modules"));
        assert!(full.markdown.contains("1 | pub fn demo() {}"));
        assert!(!full.markdown.contains("SECRET"));
        assert!(!full.markdown.contains("ignored_dependency"));
        assert!(outline.markdown.contains("目录树"));
        assert!(outline.markdown.contains("1 | fn | pub fn demo()"));
        assert_eq!(outline.char_count, outline.markdown.chars().count());
    }

    #[test]
    fn filters_secret_files_and_build_directories() {
        for path in [
            ".env",
            "src/credentials.json",
            "src/target/output.txt",
            "node_modules/a.js",
            "src/id_rsa",
        ] {
            assert!(!allowed_path(path), "{path}");
        }
        assert!(allowed_path("src/main.rs"));
        assert!(allowed_path("LICENSE"));
        assert!(contains_private_key(
            "-----BEGIN OPENSSH PRIVATE KEY-----\nexample"
        ));
    }
}
