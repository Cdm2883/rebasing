use crate::Host;
use crate::ops::blocking;
use crate::project::Project;
use ide_command::command;
use ide_core::{DocId, IdeEvent, IdeResult};
use ide_text::LineEnding;
use ide_workspace::settings::SettingsScope;
use ide_workspace::{DocumentEncoding, DocumentInfo, DocumentLanguage, FileDefaults, HistoryEntry};
use std::path::{Path, PathBuf};

/// Opens a read-only virtual document (currently only Git revisions) as an
/// editor buffer.
#[command(trust = always)]
pub async fn doc_open_virtual(host: &Host, window: &str, uri: String) -> IdeResult<DocumentInfo> {
    let project = host.project(window)?;
    if !uri.starts_with("git-revision:") {
        return Err(ide_core::IdeError::unavailable("only Git revision documents are supported"));
    }
    let revisions = project.revision_documents.clone();
    let changes = revisions.changes();
    let vd = crate::ops::vcs::revision_virtual_document(host, window, &uri, None).await?;
    let opened = blocking(move || {
        project.documents.open_virtual_from(
            &vd.uri,
            vd.language_id,
            &vd.text,
            &vd.encoding,
            vd.has_bom,
            vd.can_reload_encoding,
            None,
        )
    })
    .await?;
    revisions.refresh_if_changed_since(changes);
    Ok(opened)
}

/// The language and CodeMirror mode `path` is shown with in an editor, without opening
/// it: previews of closed files and diffs. `first_line` is the shown text's (a revision's)
/// for hashbang detection; without it the file's on disk counts.
#[command(trust = always)]
pub async fn doc_language(
    host: &Host,
    window: &str,
    path: PathBuf,
    first_line: Option<String>,
) -> IdeResult<DocumentLanguage> {
    let project = host.project(window)?;
    blocking(move || Ok(project.documents.language_of(&path, first_line.as_deref()))).await
}

/// "Reload with Encoding" (`reload`) or "Convert to Encoding"; returns the new encoding and BOM state.
#[command(trust = always)]
pub async fn doc_set_encoding(
    host: &Host,
    window: &str,
    doc: DocId,
    encoding: String,
    reload: bool,
) -> IdeResult<DocumentEncoding> {
    // Virtual documents re-read their origin (archive, language server, Git blob)
    // instead of a disk file; converting them would write to it, so it stays refused.
    let project = host.project(window)?;
    if reload
        && !project.documents.is_untitled(doc)?
        && let Some(uri) = project.documents.virtual_uri(doc)?
    {
        if !uri.starts_with("git-revision:") {
            return Err(ide_core::IdeError::unavailable("only Git revision documents can be reloaded"));
        }
        let vd = crate::ops::vcs::revision_virtual_document(host, window, &uri, Some(&encoding)).await?;
        return host
            .blocking(move || {
                project.documents.reload_virtual_with_encoding(doc, &vd.text, &vd.encoding, vd.has_bom, None)
            })
            .await;
    }
    host.blocking(move || project.documents.set_encoding(doc, &encoding, reload)).await
}

/// Keeps the encoding the user chose for a project file in the project's File Encodings
/// mappings, so the file opens in it again. A converted document is kept once it is saved:
/// until then its file is still in the old encoding. Nothing is kept for a document without
/// a file in the project.
#[command(trust = always)]
pub async fn doc_remember_encoding(host: &Host, window: &str, doc: DocId) -> IdeResult<()> {
    let project = host.project(window)?;
    blocking(move || {
        let info = project.documents.snapshot(doc)?;
        if info.uri.is_some() || project.documents.keep_encoding_when_saved(doc)? {
            return Ok(());
        }
        remember_encoding(&project, &info.path, &info.encoding)
    })
    .await
}

/// Keeps the encodings of the converted documents a save has just written.
pub(super) fn remember_saved_encodings(project: &Project) {
    for (path, encoding) in project.documents.take_saved_encodings() {
        if let Err(e) = remember_encoding(project, &path, &encoding) {
            tracing::warn!("the encoding of {} was not kept: {e}", path.display());
        }
    }
}

fn remember_encoding(project: &Project, path: &Path, encoding: &str) -> IdeResult<()> {
    const MAPPINGS: &str = "editor.encodings.mappings";
    if project.light {
        return Ok(());
    }
    let Some(file) = ide_workspace::file_defaults::mapping_key(&project.root, path) else {
        return Ok(());
    };
    if project.settings.effective().editor.encodings.mappings.get(&file).is_some_and(|kept| kept == encoding) {
        return Ok(());
    }
    let settings = project.settings.set_map_entry(SettingsScope::Project, MAPPINGS, &file, encoding.into())?;
    project.documents.set_settings_defaults(FileDefaults::from_settings(&settings, Some(&project.root)));
    project.sink.emit(IdeEvent::SettingsChanged { key: MAPPINGS.into() });
    Ok(())
}

#[command(trust = always)]
pub async fn doc_set_bom(host: &Host, window: &str, doc: DocId, has_bom: bool) -> IdeResult<DocumentEncoding> {
    // Adds or removes the BOM on a UTF-8 document; the change is written on save.
    let project = host.project(window)?;
    host.blocking(move || project.documents.set_bom(doc, has_bom)).await
}

#[command(trust = always)]
pub async fn doc_set_line_ending(host: &Host, window: &str, doc: DocId, line_ending: LineEnding) -> IdeResult<()> {
    let project = host.project(window)?;
    blocking(move || project.documents.set_line_ending(doc, line_ending)).await
}

#[command(trust = always)]
pub async fn history_list(host: &Host, window: &str, path: PathBuf) -> IdeResult<Vec<HistoryEntry>> {
    let project = host.project(window)?;
    blocking(move || project.history.list(&path)).await
}

#[command(trust = always)]
pub async fn history_content(host: &Host, window: &str, id: String) -> IdeResult<String> {
    let project = host.project(window)?;
    blocking(move || project.history.content(&id)).await
}

ide_command::domain!(
    doc_commands:
    doc_language,
    doc_open_virtual,
    doc_remember_encoding,
    doc_set_bom,
    doc_set_encoding,
    doc_set_line_ending,
    history_content,
    history_list,
);
