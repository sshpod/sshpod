//! Validate the Herdr identifiers accepted by the companion.

pub(crate) fn validate_machine(value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 128
        || value.trim() != value
        || !value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" ._-".contains(&byte))
    {
        return Err(
            "expected a Herdr machine ID or label using ASCII letters, digits, spaces, dots, underscores, or hyphens",
        );
    }
    Ok(())
}

pub(crate) fn validate_workspace(value: &str) -> Result<(), &'static str> {
    if value.len() > 128
        || !value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(
            "expected a Herdr workspace ID using ASCII letters, digits, dots, underscores, or hyphens",
        );
    }
    Ok(())
}
