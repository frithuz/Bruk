//! Repository names: `owner/repo`, from what people type or the project's remote.

/// The `owner/repo` of a `github.com` remote URL (HTTPS or SSH), or `None` for another host.
pub fn parse_repo_slug(remote_url: &str) -> Option<String> {
    let trimmed = remote_url.trim();
    let rest = trimmed
        .strip_prefix("git@github.com:")
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
        .or_else(|| trimmed.strip_prefix("ssh://github.com/"))
        .or_else(|| trimmed.strip_prefix("https://github.com/"))
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("github.com/"))?;

    let cleaned = rest.trim_end_matches('/');
    let cleaned = cleaned.strip_suffix(".git").unwrap_or(cleaned);
    let mut parts = cleaned.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() || !is_valid_segment(owner) || !is_valid_segment(repo) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// `raw` as `owner/repo`: a slug as it is, or a `github.com` URL. The error says what was given.
pub fn normalize_repo_slug(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let invalid = || format!("GitHub repository must be in 'owner/repo' format (got '{trimmed}').");
    if trimmed.is_empty() {
        return Err(invalid());
    }
    if let Some(parsed) = parse_repo_slug(trimmed) {
        return Ok(parsed);
    }
    let stripped = trimmed.trim_matches('/');
    let stripped = stripped.strip_suffix(".git").unwrap_or(stripped);
    let mut parts = stripped.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(invalid());
    };
    if !is_valid_segment(owner) || !is_valid_segment(repo) {
        return Err(invalid());
    }
    Ok(format!("{owner}/{repo}"))
}

fn is_valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}
