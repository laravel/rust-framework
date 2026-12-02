use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 100;
const MAX_FILES: usize = 7;

pub(crate) fn recent(directory: &Path, count: usize, errors_only: bool) -> Result<Vec<Value>> {
    if !(1..=MAX_ENTRIES).contains(&count) {
        bail!("entries must be between 1 and {MAX_ENTRIES}");
    }
    if !directory.try_exists()? {
        return Ok(Vec::new());
    }

    let mut files = fs::read_dir(directory)
        .with_context(|| format!("read log directory {}", directory.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    files.retain(|path| is_laravel_log(path));
    files.sort_unstable();

    let mut entries = Vec::new();
    let mut remaining = MAX_BYTES;
    for path in files.into_iter().rev().take(MAX_FILES) {
        if remaining == 0 {
            break;
        }
        let (text, read) = read_tail(&path, remaining)?;
        remaining -= read;
        let mut parsed = parse_entries(&text)
            .into_iter()
            .filter(|value| !errors_only || is_error(value))
            .collect::<Vec<_>>();
        parsed.append(&mut entries);
        entries = parsed;
    }

    if entries.len() > count {
        entries.drain(..entries.len() - count);
    }
    Ok(entries)
}

fn is_laravel_log(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("laravel.") && name.ends_with(".log"))
}

fn read_tail(path: &Path, limit: u64) -> Result<(String, u64)> {
    let mut file = File::open(path).with_context(|| format!("open log {}", path.display()))?;
    let length = file.metadata()?.len();
    let read = length.min(limit);
    file.seek(SeekFrom::Start(length - read))?;
    let mut bytes = Vec::with_capacity(read as usize);
    file.take(read).read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if read < length {
        if let Some(newline) = text.find('\n') {
            text.drain(..=newline);
        } else {
            text.clear();
        }
    }
    Ok((text, read))
}

fn parse_entries(text: &str) -> Vec<Value> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str(line) {
            entries.push(value);
        } else if let Some(level) = text_level(line) {
            entries.push(serde_json::json!({"level": level, "message": line}));
        } else if let Some(Value::Object(entry)) = entries.last_mut()
            && let Some(Value::String(message)) = entry.get_mut("message")
        {
            message.push('\n');
            message.push_str(line);
        } else {
            entries.push(Value::String(line.to_owned()));
        }
    }
    entries
}

fn text_level(line: &str) -> Option<&'static str> {
    line.split_whitespace().take(2).find_map(|word| match word {
        "TRACE" => Some("trace"),
        "DEBUG" => Some("debug"),
        "INFO" => Some("info"),
        "WARN" => Some("warn"),
        "ERROR" => Some("error"),
        _ => None,
    })
}

fn is_error(value: &Value) -> bool {
    value
        .get("level")
        .and_then(Value::as_str)
        .is_some_and(|level| matches!(level.to_ascii_lowercase().as_str(), "error" | "fatal"))
}
