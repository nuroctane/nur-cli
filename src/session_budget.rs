pub fn is_unlimited_token(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "off"
            | "none"
            | "null"
            | "nil"
            | "unlimited"
            | "unlimit"
            | "inf"
            | "infinity"
            | "infinite"
            | "∞"
            | "-"
            | "clear"
            | "reset"
    )
}

pub fn cost(value: &str) -> Result<Option<f64>, &'static str> {
    if is_unlimited_token(value) {
        return Ok(None);
    }
    match value.parse::<f64>() {
        Ok(0.0) => Ok(None),
        Ok(value) if value.is_finite() && value > 0.0 => Ok(Some(value)),
        _ => Err("cost must be a positive number, or unlimited|0|off"),
    }
}

pub fn tokens(value: &str) -> Result<Option<u64>, &'static str> {
    if is_unlimited_token(value) {
        return Ok(None);
    }
    match value.parse::<u64>() {
        Ok(0) => Ok(None),
        Ok(value) => Ok(Some(value)),
        _ => Err("tokens must be a positive integer, or unlimited|0|off"),
    }
}

pub fn turns(value: &str) -> Result<u32, &'static str> {
    if is_unlimited_token(value) {
        return Ok(0);
    }
    match value.parse::<u32>() {
        Ok(value) if value <= 1_000_000 => Ok(value),
        _ => Err("turns must be a positive integer ≤ 1000000, or unlimited|0|off"),
    }
}
