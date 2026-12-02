pub(super) fn bytes(bytes: Option<u64>, supported: bool) -> String {
    if !supported {
        return "Not supported".to_owned();
    }
    let Some(bytes) = bytes else {
        return "—".to_owned();
    };
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

pub(super) fn optional(value: Option<&str>, supported: bool) -> String {
    if supported {
        value.unwrap_or("—").to_owned()
    } else {
        "Not supported".to_owned()
    }
}
