use common::{PathItem, Response};
use std::path::{Path, PathBuf};

pub(crate) fn query_path_suggestions(path: &str) -> Response {
    // 处理路径：如果是空的，使用当前目录
    let input_path = if path.is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(path)
    };

    // 确定要搜索的目录和前缀
    let (search_dir, prefix) = if input_path.is_dir() {
        (input_path, String::new())
    } else {
        let parent = input_path.parent().unwrap_or(Path::new("."));
        let file_name = input_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        (dir.to_path_buf(), file_name.to_lowercase())
    };

    let mut suggestions = Vec::new();
    if let Ok(entries) = std::fs::read_dir(search_dir) {
        for entry in entries.flatten() {
            if !prefix.is_empty()
                && !entry
                    .file_name()
                    .to_string_lossy()
                    .to_lowercase()
                    .starts_with(&prefix)
            {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            #[cfg(windows)]
            let is_executable = path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
            #[cfg(unix)]
            let is_executable = {
                use std::os::unix::fs::PermissionsExt;
                entry
                    .metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            };
            suggestions.push(PathItem {
                path: path.to_string_lossy().into_owned(),
                is_dir: kind.is_dir(),
                is_executable: kind.is_file() && is_executable,
            });
        }
    }

    // 每个候选路径只做一次大小写转换。
    suggestions
        .sort_by_cached_key(|item| (!item.is_dir, !item.is_executable, item.path.to_lowercase()));
    suggestions.truncate(50);
    Response::PathSuggestions(suggestions)
}
