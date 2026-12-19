use super::ManifestDependency;

fn module_path(path: &str) -> bool {
    let Some(domain) = path.split('/').next() else { return false };
    path.len() <= 512
        && domain.contains('.')
        && !domain.starts_with(['.', '-'])
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.ends_with('.')
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
        })
}

/// Finds the version at a UTF-16 offset, including incomplete require lines.
pub fn dependency_at(text: &str, offset: u32) -> Option<ManifestDependency> {
    let mut block = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let line_len = line.encode_utf16().count() as u32;
        let code = line.split("//").next()?.trim_end_matches(['\r', '\n']);
        let trimmed = code.trim();
        if offset < start + line_len || offset == start + line_len && !line.ends_with('\n') {
            let body = match block {
                Some("require") => code.trim_start(),
                None => code.trim_start().strip_prefix("require")?.strip_prefix([' ', '\t'])?.trim_start(),
                _ => return None,
            };
            let (path, rest) = body.split_once([' ', '\t'])?;
            let package = path.trim_matches('"');
            if !module_path(package) {
                return None;
            }
            let version = rest.trim_start();
            let token = version.split_ascii_whitespace().next().unwrap_or_default();
            let from = start + code[..code.len() - version.len()].encode_utf16().count() as u32;
            let (requirement, from) = match token.strip_prefix('"') {
                Some(quoted) => (quoted.strip_suffix('"').unwrap_or(quoted), from + 1),
                None => (token, from),
            };
            let to = from + requirement.encode_utf16().count() as u32;
            return (from <= offset && offset <= to).then(|| ManifestDependency {
                package: package.to_owned(),
                requirement: requirement.to_owned(),
                from,
                to,
            });
        }
        if trimmed == ")" {
            block = None;
        } else if block.is_none() {
            block = trimmed.strip_suffix('(').map(str::trim);
        }
        start += line_len;
    }
    None
}

/// Go lists versions in ascending semantic order. Ignore tool output unrelated to versions.
pub fn listed_versions(output: &str) -> Vec<String> {
    output
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| line.strip_prefix('v').is_some_and(|version| semver::Version::parse(version).is_ok()))
        .map(str::to_owned)
        .collect()
}

