//! 轻量级跨平台持久化滚动日志、敏感信息脱敏与崩溃钩子模块（零第三方日志库依赖）。
//!
//! 设计约束：
//! - 严格遵循 DozeWall 极低占用原则：按需追加写入，无后台常驻线程，几乎零额外内存；
//! - `dozewalld` 与 `dozewall-ui` 各自独立写入 `dozewalld.log` / `dozewall-ui.log`，避免 Windows 文件锁冲突；
//! - 单文件达到 `MAX_LOG_FILE_BYTES`（1 MiB）自动轮转至 `.log.1`（每组件最多 2 份，整套日志封顶约 4 MiB）；
//! - 写入前强制执行敏感信息脱敏（防 Basic/Bearer Token、URL 内嵌密码或明文密码字段意外落盘）。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::logs_dir;

/// 单个日志文件的最大体积（1 MiB）；超过后自动轮转至 `<component>.log.1`。
pub const MAX_LOG_FILE_BYTES: u64 = 1024 * 1024;

/// 日志级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
    Fatal,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
        }
    }
}

/// 进程内文件追加互斥锁，确保多线程同进程写入或轮转时不会交错撕裂行。
static LOG_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 将原始日志文本规范为单行并对常见凭据模式执行兜底脱敏。
pub fn redact_sensitive_text(raw: &str) -> String {
    let single_line: String = raw
        .chars()
        .map(|ch| match ch {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = single_line.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let step1 = redact_url_userinfo(trimmed);
    let step2 = redact_auth_headers(&step1);
    redact_password_kv(&step2)
}

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let prefix_end = scheme_pos + 3;
        out.push_str(&rest[..prefix_end]);
        let after_scheme = &rest[prefix_end..];
        let token_end = after_scheme
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>'))
            .unwrap_or(after_scheme.len());
        let url_body = &after_scheme[..token_end];
        let authority_end = url_body.find(['/', '?', '#']).unwrap_or(url_body.len());
        let authority = &url_body[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("[REDACTED]@");
            out.push_str(&url_body[at_pos + 1..]);
        } else {
            out.push_str(url_body);
        }
        rest = &after_scheme[token_end..];
    }
    out.push_str(rest);
    out
}

fn redact_auth_headers(input: &str) -> String {
    let mut out = input.to_string();
    for prefix in ["Authorization: Basic ", "Authorization: Bearer ", "authorization: basic ", "authorization: bearer "] {
        while let Some(pos) = out.find(prefix) {
            let val_start = pos + prefix.len();
            let val_len = out[val_start..]
                .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | ')'))
                .unwrap_or(out.len() - val_start);
            let replacement = if prefix.to_ascii_lowercase().contains("basic") {
                "Authorization: Basic [REDACTED]"
            } else {
                "Authorization: Bearer [REDACTED]"
            };
            if &out[val_start..val_start + val_len] == "[REDACTED]" {
                break;
            }
            out.replace_range(pos..val_start + val_len, replacement);
        }
    }
    out
}

fn redact_password_kv(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let bytes = input.as_bytes();

    while cursor < input.len() {
        let next_match = ["\"password\"", "password=", "passwd=", "token="]
            .iter()
            .filter_map(|pat| lower[cursor..].find(pat).map(|offset| (cursor + offset, *pat)))
            .min_by_key(|(pos, _)| *pos);

        let Some((match_pos, pat)) = next_match else {
            out.push_str(&input[cursor..]);
            break;
        };

        out.push_str(&input[cursor..match_pos]);
        if pat == "\"password\"" {
            let after_key = match_pos + pat.len();
            let tail = &input[after_key..];
            if let Some(colon_off) = tail.find(':') {
                let val_region = &tail[colon_off + 1..];
                let ws_len = val_region.len() - val_region.trim_start().len();
                let val_start_abs = after_key + colon_off + 1 + ws_len;
                if bytes.get(val_start_abs) == Some(&b'"') {
                    let inner_start = val_start_abs + 1;
                    let end_quote = input[inner_start..]
                        .find('"')
                        .map(|o| inner_start + o + 1)
                        .unwrap_or(input.len());
                    out.push_str("\"password\":\"[REDACTED]\"");
                    cursor = end_quote;
                    continue;
                }
            }
            out.push_str(&input[match_pos..after_key]);
            cursor = after_key;
        } else {
            let key_end = match_pos + pat.len();
            out.push_str(&input[match_pos..key_end]);
            out.push_str("[REDACTED]");
            let val_len = input[key_end..]
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | ';' | ',' | '"' | '\'' | ')'))
                .unwrap_or(input.len() - key_end);
            cursor = key_end + val_len;
        }
    }

    out
}

/// 不依赖第三方时间库生成 UTC `YYYY-MM-DD HH:MM:SS` 时间戳（用于崩溃钩子与兜底场景）。
pub fn utc_datetime_ymdhms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_utc(secs)
}

fn format_unix_secs_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;

    // Howard Hinnant civil_from_days 算法（公历精确换算，零依赖）
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// 向指定日志目录中的 `<component>.log` 写入一条带滚动上限与自动脱敏的日志。
pub fn append_log_line(
    dir: &Path,
    component: &str,
    level: LogLevel,
    timestamp: &str,
    message: &str,
) {
    append_log_line_with_limit(dir, component, level, timestamp, message, MAX_LOG_FILE_BYTES);
}

/// 向默认应用数据目录 `logs/<component>.log` 追加一条滚动日志。
pub fn append_default_log(component: &str, level: LogLevel, timestamp: &str, message: &str) {
    append_log_line(&logs_dir(), component, level, timestamp, message);
}

fn append_log_line_with_limit(
    dir: &Path,
    component: &str,
    level: LogLevel,
    timestamp: &str,
    message: &str,
    max_bytes: u64,
) {
    let cleaned = redact_sensitive_text(message);
    if cleaned.is_empty() {
        return;
    }

    let _guard = LOG_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if fs::create_dir_all(dir).is_err() {
        return;
    }

    let safe_comp = sanitize_component_name(component);
    let active_path = dir.join(format!("{safe_comp}.log"));
    let backup_path = dir.join(format!("{safe_comp}.log.1"));

    if let Ok(meta) = fs::metadata(&active_path)
        && meta.len() >= max_bytes
    {
        let _ = fs::remove_file(&backup_path);
        let _ = fs::rename(&active_path, &backup_path);
    }

    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&active_path)
    {
        let _ = writeln!(
            file,
            "[{timestamp}] [{}] [{safe_comp}] {cleaned}",
            level.as_str()
        );
    }
}

/// 安装进程崩溃钩子：即便在 `panic = "abort"` 的正式版下，也会在进程终止前把崩溃位置与原因落盘到滚动日志。
pub fn install_panic_log_hook(component: &'static str) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let ts = format!("{} UTC", utc_datetime_ymdhms());
        append_default_log(
            component,
            LogLevel::Fatal,
            &ts,
            &format!("进程异常崩溃 (PANIC @ {location}): {payload}"),
        );
        prev(info);
    }));
}

/// 读取单个组件滚动日志（`.log.1` + `.log`）的末尾最多 `max_lines` 行（按时间由旧到新排列）。
pub fn read_component_tail_lines(dir: &Path, component: &str, max_lines: usize) -> Vec<String> {
    if max_lines == 0 || !dir.is_dir() {
        return Vec::new();
    }
    let safe_comp = sanitize_component_name(component);
    let mut lines = Vec::new();
    for path in [
        dir.join(format!("{safe_comp}.log.1")),
        dir.join(format!("{safe_comp}.log")),
    ] {
        if let Ok(raw) = fs::read_to_string(&path) {
            for line in raw.lines() {
                let t = line.trim();
                if !t.is_empty() {
                    lines.push(t.to_string());
                }
            }
        }
    }
    if lines.len() > max_lines {
        lines.split_off(lines.len() - max_lines)
    } else {
        lines
    }
}

/// 合并读取 `dozewalld` 与 `dozewall-ui` 的持久化滚动日志，按时间戳排序并返回最新 `max_lines` 条（由新到旧）。
pub fn read_merged_recent_logs(dir: &Path, max_lines: usize) -> Vec<String> {
    if max_lines == 0 || !dir.is_dir() {
        return Vec::new();
    }
    let mut combined: Vec<(String, usize, String)> = Vec::new();
    let mut seq = 0usize;
    for comp in ["dozewalld", "dozewall-ui"] {
        for line in read_component_tail_lines(dir, comp, max_lines) {
            let key = extract_sort_timestamp(&line);
            combined.push((key, seq, line));
            seq += 1;
        }
    }
    // 按时间从新到旧排序，同秒保持写入逆序
    combined.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    combined
        .into_iter()
        .take(max_lines)
        .map(|(_, _, line)| line)
        .collect()
}

/// 统计日志目录总体积（字节）。
pub fn compute_logs_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// 清理日志目录下的所有滚动日志文件与历史导出报告，返回释放的字节数。
pub fn clear_log_files(dir: &Path) -> Result<u64, String> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let _guard = LOG_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut freed = 0u64;
    let entries = fs::read_dir(dir).map_err(|e| format!("读取日志目录失败: {e}"))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let is_managed = name.ends_with(".log")
            || name.ends_with(".log.1")
            || name == "dozewall-diagnostics.txt";
        if !is_managed {
            continue;
        }
        let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(&path).is_ok() {
            freed = freed.saturating_add(len);
        }
    }
    Ok(freed)
}

fn sanitize_component_name(component: &str) -> String {
    let filtered: String = component
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if filtered.is_empty() {
        "dozewall".to_string()
    } else {
        filtered
    }
}

fn extract_sort_timestamp(line: &str) -> String {
    if let Some(rest) = line.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        return rest[..end].to_string();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_credentials_in_urls_headers_and_kv_fields() {
        let raw = "Sync failed https://alice:s3cr3t!@dav.example.com/path Authorization: Basic YWxpY2U6c2VjcmV0 \"password\": \"topsecret\" token=abc123\nnext line";
        let out = redact_sensitive_text(raw);
        assert!(!out.contains("s3cr3t!"), "URL 密码未脱敏: {out}");
        assert!(!out.contains("YWxpY2U6c2VjcmV0"), "Basic Token 未脱敏: {out}");
        assert!(!out.contains("topsecret"), "JSON 密码未脱敏: {out}");
        assert!(!out.contains("abc123"), "token 参数未脱敏: {out}");
        assert!(!out.contains('\n'), "换行应归一化为单行: {out}");
        assert!(out.contains("https://[REDACTED]@dav.example.com/path"));
        assert!(out.contains("Authorization: Basic [REDACTED]"));
        assert!(out.contains("\"password\":\"[REDACTED]\""));
        assert!(out.contains("token=[REDACTED]"));
    }

    #[test]
    fn rotates_log_file_when_exceeding_cap_and_merges_chronologically() {
        let dir = std::env::temp_dir().join(format!(
            "dozewall-log-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);

        // 触发 200 字节小阈值轮转验证
        append_log_line_with_limit(
            &dir,
            "dozewalld",
            LogLevel::Info,
            "2026-12-29 08:00:01",
            "第一条启动消息——长度足够占满小测试配额触发滚动切换检查",
            120,
        );
        append_log_line_with_limit(
            &dir,
            "dozewalld",
            LogLevel::Warn,
            "2026-12-29 08:00:05",
            "第二条告警消息——应触发轮转并落入新 log 文件",
            120,
        );
        append_log_line_with_limit(
            &dir,
            "dozewall-ui",
            LogLevel::Error,
            "2026-12-29 08:00:03",
            "管理界面测试报错",
            1024,
        );

        assert!(dir.join("dozewalld.log.1").is_file());
        assert!(dir.join("dozewalld.log").is_file());
        assert!(compute_logs_size_bytes(&dir) > 0);

        let merged = read_merged_recent_logs(&dir, 10);
        assert_eq!(merged.len(), 3);
        assert!(merged[0].contains("08:00:05") && merged[0].contains("[WARN]"));
        assert!(merged[1].contains("08:00:03") && merged[1].contains("[ERROR]"));
        assert!(merged[2].contains("08:00:01") && merged[2].contains("[INFO]"));

        let freed = clear_log_files(&dir).expect("clear logs");
        assert!(freed > 0);
        assert_eq!(compute_logs_size_bytes(&dir), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_known_unix_epoch_timestamps_accurately() {
        assert_eq!(format_unix_secs_utc(0), "1970-01-01 00:00:00");
        assert_eq!(format_unix_secs_utc(1_767_000_000), "2025-12-29 09:20:00");
    }
}
