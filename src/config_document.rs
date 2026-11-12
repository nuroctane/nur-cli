fn read(path: &std::path::Path) -> Result<Option<String>, String> {
    match crate::config::read_replaced_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub fn update(
    edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<(), String>,
) -> Result<(), String> {
    crate::config::ensure_dirs().map_err(|error| error.to_string())?;
    let path = crate::config::config_path();
    let original = read(&path)?;
    let mut document = original
        .as_deref()
        .unwrap_or("")
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| error.to_string())?;
    edit(&mut document)?;
    if read(&path)? != original {
        return Err("configuration changed while saving; retry the command".into());
    }
    crate::config::atomic_write(&path, document.to_string().as_bytes())
        .map_err(|error| error.to_string())
}

pub fn set_value(
    table: &mut dyn toml_edit::TableLike,
    key: &str,
    new_value: toml_edit::Value,
) -> Result<(), String> {
    let expected = new_value.type_name();
    let item = table
        .entry(key)
        .or_insert(toml_edit::Item::Value(new_value.clone()));
    let value = item
        .as_value_mut()
        .filter(|value| value.type_name() == expected)
        .ok_or_else(|| format!("{key} is not a {expected}"))?;
    let decor = value.decor().clone();
    *value = new_value;
    *value.decor_mut() = decor;
    Ok(())
}
