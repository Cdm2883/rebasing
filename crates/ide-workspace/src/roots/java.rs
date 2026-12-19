use super::{ProjectRoots, RootKind};
use ide_core::settings::ProjectStructureSettings;
use std::path::{Component, Path};

/// Source paths for jdtls's unmanaged project, relative to its workspace folder.
/// Maven, Gradle and Eclipse own their source model; other layouts retain jdtls inference.
pub fn unmanaged_java_source_paths(
    project: &Path,
    server_root: &Path,
    settings: &ProjectStructureSettings,
) -> Option<Vec<String>> {
    if ["pom.xml", "build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", ".project"]
        .iter()
        .any(|name| server_root.join(name).is_file())
    {
        return None;
    }
    let roots = ProjectRoots::compute(Vec::new(), settings);
    let mut paths: Vec<String> = roots
        .roots
        .iter()
        .filter(|r| matches!(r.kind, RootKind::Source | RootKind::Test))
        .filter(|r| Path::new(&r.path).components().all(|c| matches!(c, Component::Normal(_))))
        .filter_map(|r| {
            let absolute = project.join(&r.path);
            let relative = absolute.strip_prefix(server_root).ok()?;
            let path = relative.to_string_lossy().replace('\\', "/");
            Some(if path.is_empty() { ".".into() } else { path })
        })
        .collect();
    if paths.is_empty() {
        // jdtls can infer the package directory itself as a source root. Give
        // conventional layouts an unambiguous base without guessing other layouts.
        paths = ["src/main/java", "src/test/java"]
            .into_iter()
            .filter(|p| server_root.join(p).is_dir())
            .map(str::to_owned)
            .collect();
        if paths.is_empty() && server_root.join("src").is_dir() {
            paths.push("src".into());
        }
    }
    (!paths.is_empty()).then_some(paths)
}

