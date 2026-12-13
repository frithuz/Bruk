/// Resolve only lexical paths. Never open a link, even during generation.
pub fn relative(source: &str, path: &str) -> Option<String> {
    if path.is_empty() {
        return Some(source.into());
    }
    if path.starts_with('/') || path.contains(':') {
        return None;
    }
    let mut parts: Vec<_> = source.split('/').collect();
    parts.pop();
    for part in path.split('/') {
        match part {
            ".." => {
                parts.pop()?;
            }
            "." | "" => (),
            name => parts.push(name),
        }
    }
    if path.ends_with('/') {
        parts.push("README.md")
    }
    Some(parts.join("/"))
}
