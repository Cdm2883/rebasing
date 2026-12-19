//! The font families installed on this machine, for the font pickers in
//! Settings (editor, typography fallback, terminal, UI font).
//!
//! Each platform asks the native font system for installed families: CoreText on
//! macOS, DirectWrite on Windows, fontconfig (`fc-list`) on Linux and the BSDs.
//! The list is read on first use and cached until explicitly refreshed; the
//! query can take a few hundred milliseconds, so callers run it off the UI and
//! command threads.

use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// One installed family. `monospaced` is the font system's own flag (fixed
/// pitch; on Linux also fontconfig's dual-width CJK monospace).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FontFamily {
    pub name: String,
    pub monospaced: bool,
}

/// PANOSE bProportion value 9 means "Monospaced"; DirectWrite's
/// `IsMonospacedFont` alone misses fonts that only carry this classification.
const PANOSE_MONOSPACED: u8 = 9;

/// One face counts as monospaced when the font system flags it fixed pitch, its
/// PANOSE proportion is "Monospaced", or its glyph advances are uniform
/// (fonts with wrong/missing metadata, e.g. bitmap-style TTFs).
#[cfg_attr(not(windows), allow(dead_code))]
fn face_is_mono(is_monospaced_font: bool, panose_proportion: u8, advances_equal: bool) -> bool {
    is_monospaced_font || panose_proportion == PANOSE_MONOSPACED || advances_equal
}

type Cache = Mutex<Option<Arc<[FontFamily]>>>;

/// The installed families, sorted case-insensitively, read on first use and
/// re-queried when `refresh` is true.
pub fn families(refresh: bool) -> Arc<[FontFamily]> {
    static CACHE: Cache = Mutex::new(None);
    cached(&CACHE, refresh, imp::list)
}

fn cached(cache: &Cache, refresh: bool, list: impl FnOnce(bool) -> Vec<(String, bool)>) -> Arc<[FontFamily]> {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if !refresh && let Some(families) = guard.as_ref() {
        return Arc::clone(families);
    }
    let families: Arc<[FontFamily]> = normalize(list(refresh)).into();
    *guard = Some(Arc::clone(&families));
    families
}

/// Merges the per-face records a font system reports into one entry per
/// family: trimmed, without empty or hidden (`.`-prefixed system UI) names,
/// monospaced when any face is, sorted case-insensitively.
pub fn normalize(faces: impl IntoIterator<Item = (String, bool)>) -> Vec<FontFamily> {
    let mut by_key: BTreeMap<(String, String), bool> = BTreeMap::new();
    for (name, mono) in faces {
        let name = name.trim();
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        *by_key.entry((name.to_lowercase(), name.to_owned())).or_default() |= mono;
    }
    let mut out: Vec<FontFamily> = Vec::with_capacity(by_key.len());
    for ((key, name), monospaced) in by_key {
        // Same family under two casings (one font file each): keep the first.
        if let Some(last) = out.last_mut()
            && last.name.to_lowercase() == key
        {
            last.monospaced |= monospaced;
            continue;
        }
        out.push(FontFamily { name, monospaced });
    }
    out
}

/// Parses `fc-list -f '%{family[0]}\t%{spacing}\n'`: one line per face, the
/// spacing empty (proportional) or fontconfig's number or name for it.
pub fn parse_fc_list(output: &str) -> Vec<(String, bool)> {
    output
        .lines()
        .filter_map(|line| {
            let (family, spacing) = line.split_once('\t').unwrap_or((line, ""));
            let family = family.replace("\\-", "-");
            let mono = match spacing.trim() {
                "dual" | "mono" | "charcell" => true,
                s => s.parse::<u32>().is_ok_and(|n| n >= 90),
            };
            (!family.trim().is_empty()).then_some((family, mono))
        })
        .collect()
}

/// Binary font bundle: little-endian u32 JSON-header length, a face metadata
/// array, then raw font bytes. Paths never cross IPC; only font-system-enumerated
/// files under standard font directories can be read, selected by family name.
/// Includes only the nearest regular/bold faces and their optional italics.
pub fn user_font_data(family: &str) -> std::io::Result<Vec<u8>> {
    let entries = imp::user_faces();
    bundle_family(family, &entries)
}

#[derive(Debug)]
struct UserFace {
    family: String,
    path: std::path::PathBuf,
    weight: u16,
    italic: bool,
}

#[cfg(any(unix, windows, test))]
fn user_font_path(path: &std::path::Path, roots: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    let path = path.canonicalize().ok()?;
    roots.iter().any(|root| path.starts_with(root)).then_some(path)
}

fn family_faces<'a>(family: &str, entries: &'a [UserFace]) -> Vec<&'a UserFace> {
    let mut selected: Vec<&UserFace> = Vec::new();
    for italic in [false, true] {
        for weight in [400u16, 700] {
            let closest = entries
                .iter()
                .filter(|e| e.family.eq_ignore_ascii_case(family.trim()) && e.italic == italic)
                .min_by_key(|e| (e.weight.abs_diff(weight), e.weight, &e.path));
            if let Some(face) = closest
                && !selected.iter().any(|f| std::ptr::eq(*f, face))
            {
                selected.push(face);
            }
        }
    }
    selected
}

fn bundle_family(family: &str, entries: &[UserFace]) -> std::io::Result<Vec<u8>> {
    #[derive(Serialize)]
    struct Face {
        weight: u16,
        style: &'static str,
        offset: usize,
        length: usize,
    }
    let mut faces = Vec::new();
    let mut data = Vec::new();
    let mut files = BTreeMap::new();
    // Bound large CJK families to regular/bold and their nearest italic faces.
    for entry in family_faces(family, entries) {
        // Reject a file replaced by a symlink after enumeration.
        if entry.path.canonicalize()? != entry.path {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Font file changed"));
        }
        let (offset, length) = if let Some(range) = files.get(&entry.path) {
            *range
        } else {
            let bytes = std::fs::read(&entry.path)?;
            let range = (data.len(), bytes.len());
            data.extend(bytes);
            files.insert(entry.path.clone(), range);
            range
        };
        faces.push(Face {
            weight: entry.weight,
            style: if entry.italic { "italic" } else { "normal" },
            offset,
            length,
        });
    }
    if faces.is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "No installed user font family"));
    }
    let header = serde_json::to_vec(&faces)?;
    let mut out = (header.len() as u32).to_le_bytes().to_vec();
    out.extend(header);
    out.extend(data);
    Ok(out)
}

/// Maps a fontconfig `FC_WEIGHT_*` value (0–210) to the nearest CSS weight (100–900).
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn fc_weight_to_css(fc: i32) -> u16 {
    [(0, 100), (40, 200), (50, 300), (80, 400), (100, 500), (180, 600), (200, 700), (205, 800), (210, 900)]
        .into_iter()
        .min_by_key(|(w, _)| fc.abs_diff(*w))
        .map_or(400, |(_, css)| css)
}

/// Parses `fc-list -f '%{family[0]}\t%{file}\t%{weight}\t%{slant}\n'`, keeping only canonicalized
/// font files under `roots`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn parse_fc_faces(output: &str, roots: &[std::path::PathBuf]) -> Vec<UserFace> {
    let mut seen = std::collections::BTreeSet::new();
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let family = parts.next()?.replace("\\-", "-");
            let family = family.trim();
            let file = parts.next()?.trim();
            let weight = parts.next()?.trim();
            let slant = parts.next()?.trim();
            if family.is_empty() || file.is_empty() || parts.next().is_some() {
                return None;
            }
            let path = user_font_path(std::path::Path::new(file), roots)?;
            let weight = fc_weight_to_css(weight.parse::<i32>().unwrap_or(80));
            // FC_SLANT_ROMAN = 0, FC_SLANT_ITALIC = 100, FC_SLANT_OBLIQUE = 110.
            let italic = slant.parse::<i32>().unwrap_or(0) >= 100;
            if !seen.insert((family.to_owned(), path.clone(), weight, italic)) {
                return None;
            }
            Some(UserFace { family: family.to_owned(), path, weight, italic })
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType, CFURL};
    use objc2_core_text::{
        CTFontCollection, CTFontDescriptor, CTFontSymbolicTraits, kCTFontFamilyNameAttribute, kCTFontSymbolicTrait,
        kCTFontTraitsAttribute, kCTFontURLAttribute, kCTFontWeightTrait,
    };

    pub(crate) fn user_faces() -> Vec<super::UserFace> {
        let mut roots = vec![std::path::PathBuf::from("/Library/Fonts")];
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(std::path::PathBuf::from(home).join("Library/Fonts"));
        }
        let roots: Vec<_> = roots.into_iter().filter_map(|r| r.canonicalize().ok()).collect();
        // SAFETY: CoreText descriptors carry documented CFString, CFURL and trait dictionary values.
        unsafe {
            let collection = CTFontCollection::from_available_fonts(None);
            let Some(descriptors) = collection.matching_font_descriptors() else {
                return Vec::new();
            };
            let mut seen = std::collections::BTreeSet::new();
            descriptors
                .cast_unchecked::<CTFontDescriptor>()
                .iter()
                .filter_map(|d| {
                    let family = d.attribute(kCTFontFamilyNameAttribute)?.downcast::<CFString>().ok()?.to_string();
                    let path = d.attribute(kCTFontURLAttribute)?.downcast::<CFURL>().ok()?.to_file_path()?;
                    let path = super::user_font_path(&path, &roots)?;
                    let traits = d.attribute(kCTFontTraitsAttribute)?.downcast::<CFDictionary>().ok()?;
                    let traits = traits.cast_unchecked::<CFString, CFType>();
                    let symbolic = traits
                        .get(kCTFontSymbolicTrait)
                        .and_then(|n| n.downcast::<CFNumber>().ok())
                        .and_then(|n| n.as_i64())
                        .unwrap_or(0) as u32;
                    let weight = traits
                        .get(kCTFontWeightTrait)
                        .and_then(|n| n.downcast::<CFNumber>().ok())
                        .and_then(|n| n.as_f64())
                        .unwrap_or(0.0);
                    // CoreText's normalized weight values corresponding to CSS's nine standard weights.
                    let weight = [
                        (-0.8, 100),
                        (-0.6, 200),
                        (-0.4, 300),
                        (0.0, 400),
                        (0.23, 500),
                        (0.3, 600),
                        (0.4, 700),
                        (0.56, 800),
                        (0.62, 900),
                    ]
                    .into_iter()
                    .min_by(|(a, _), (b, _)| (weight - a).abs().total_cmp(&(weight - b).abs()))?
                    .1;
                    let italic = symbolic & CTFontSymbolicTraits::TraitItalic.0 != 0;
                    if !seen.insert((family.clone(), path.clone(), weight, italic)) {
                        return None;
                    }
                    Some(super::UserFace { family, path, weight, italic })
                })
                .collect()
        }
    }

    /// Every face CoreText makes available to this process, as (family, fixed pitch).
    pub(crate) fn list(_refresh: bool) -> Vec<(String, bool)> {
        // SAFETY: CoreText's documented types: the matching descriptors array
        // holds CTFontDescriptors and the traits dictionary maps CFString keys.
        unsafe {
            let collection = CTFontCollection::from_available_fonts(None);
            let Some(descriptors) = collection.matching_font_descriptors() else {
                return Vec::new();
            };
            let descriptors: &CFArray<CTFontDescriptor> = descriptors.cast_unchecked();
            descriptors
                .iter()
                .filter_map(|d| {
                    let name = d.attribute(kCTFontFamilyNameAttribute)?.downcast::<CFString>().ok()?.to_string();
                    let traits = d
                        .attribute(kCTFontTraitsAttribute)
                        .and_then(|t| t.downcast::<CFDictionary>().ok())
                        .and_then(|t| t.cast_unchecked::<CFString, CFType>().get(kCTFontSymbolicTrait))
                        .and_then(|n| n.downcast::<CFNumber>().ok())
                        .and_then(|n| n.as_i64())
                        .unwrap_or(0);
                    Some((name, traits as u32 & CTFontSymbolicTraits::TraitMonoSpace.0 != 0))
                })
                .collect()
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STYLE_NORMAL, DWriteCreateFactory, IDWriteFactory, IDWriteFactory3,
        IDWriteFactory5, IDWriteFont, IDWriteFont1, IDWriteFontCollection, IDWriteFontFace, IDWriteFontFace1,
        IDWriteFontFamily, IDWriteFontFile, IDWriteLocalFontFileLoader, IDWriteLocalizedStrings,
    };
    use windows::core::{BOOL, Interface, PCWSTR, w};

    /// The installed families, named in English when the family has an
    /// English name (what CSS matches), else its first name.
    pub(crate) fn list(refresh: bool) -> Vec<(String, bool)> {
        // SAFETY: plain DirectWrite COM calls on interfaces we own.
        unsafe { read(refresh) }.unwrap_or_default()
    }

    pub(crate) fn user_faces() -> Vec<super::UserFace> {
        // SAFETY: plain DirectWrite COM calls on interfaces we own.
        unsafe { read_user_faces() }.unwrap_or_default()
    }

    fn font_roots() -> Vec<std::path::PathBuf> {
        let mut roots = Vec::new();
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            roots.push(std::path::PathBuf::from(local_app_data).join(r"Microsoft\Windows\Fonts"));
        }
        if let Some(windir) = std::env::var_os("WINDIR") {
            roots.push(std::path::PathBuf::from(windir).join("Fonts"));
        }
        roots.into_iter().filter_map(|r| r.canonicalize().ok()).collect()
    }

    unsafe fn read_user_faces() -> windows::core::Result<Vec<super::UserFace>> {
        let roots = font_roots();
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let factory: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
        let mut seen = std::collections::BTreeSet::new();
        let mut faces = Vec::new();
        if let Some(collection) = unsafe { system_collection(&factory, false) }? {
            unsafe { collect_user_faces(&collection, &roots, &mut seen, &mut faces) };
        }
        if let Some(collection) = unsafe { user_dir_collection(&factory) } {
            unsafe { collect_user_faces(&collection, &roots, &mut seen, &mut faces) };
        }
        Ok(faces)
    }

    unsafe fn system_collection(
        factory: &IDWriteFactory,
        refresh: bool,
    ) -> windows::core::Result<Option<IDWriteFontCollection>> {
        if let Ok(factory3) = factory.cast::<IDWriteFactory3>() {
            let mut local = None;
            if unsafe { factory3.GetSystemFontCollection(false, &mut local, refresh) }.is_ok() {
                return Ok(local.map(Into::into));
            }
        }
        let mut collection = None;
        unsafe { factory.GetSystemFontCollection(&mut collection, refresh) }?;
        Ok(collection)
    }

    unsafe fn collect_user_faces(
        collection: &IDWriteFontCollection,
        roots: &[std::path::PathBuf],
        seen: &mut std::collections::BTreeSet<(String, std::path::PathBuf, u16, bool)>,
        out: &mut Vec<super::UserFace>,
    ) {
        for i in 0..unsafe { collection.GetFontFamilyCount() } {
            let Ok(family) = (unsafe { collection.GetFontFamily(i) }) else {
                continue;
            };
            let Some(name) = unsafe { family.GetFamilyNames() }.ok().and_then(|n| unsafe { english(&n) }) else {
                continue;
            };
            for j in 0..unsafe { family.GetFontCount() } {
                let Ok(font) = (unsafe { family.GetFont(j) }) else {
                    continue;
                };
                let Ok(face) = (unsafe { font.CreateFontFace() }) else {
                    continue;
                };
                let Some(path) = (unsafe { font_face_path(&face) }) else {
                    continue;
                };
                let Some(path) = super::user_font_path(&path, roots) else {
                    continue;
                };
                let weight = unsafe { font.GetWeight() }.0.clamp(100, 900) as u16;
                let italic = unsafe { font.GetStyle() } != DWRITE_FONT_STYLE_NORMAL;
                if seen.insert((name.clone(), path.clone(), weight, italic)) {
                    out.push(super::UserFace { family: name.clone(), path, weight, italic });
                }
            }
        }
    }

    unsafe fn font_face_path(face: &IDWriteFontFace) -> Option<std::path::PathBuf> {
        let mut count = 0u32;
        unsafe { face.GetFiles(&mut count, None) }.ok()?;
        if count == 0 {
            return None;
        }
        let mut files: Vec<Option<IDWriteFontFile>> = vec![None; count as usize];
        unsafe { face.GetFiles(&mut count, Some(files.as_mut_ptr())) }.ok()?;
        let file = files.into_iter().next().flatten()?;
        let loader: IDWriteLocalFontFileLoader = unsafe { file.GetLoader() }.ok()?.cast().ok()?;
        let mut key = std::ptr::null_mut();
        let mut key_size = 0u32;
        unsafe { file.GetReferenceKey(&mut key, &mut key_size) }.ok()?;
        let len = unsafe { loader.GetFilePathLengthFromKey(key, key_size) }.ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        unsafe { loader.GetFilePathFromKey(key, key_size, &mut buf) }.ok()?;
        Some(std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
    }

    unsafe fn read(refresh: bool) -> windows::core::Result<Vec<(String, bool)>> {
        let factory: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
        let mut faces = Vec::new();
        // Windows 10+: the newer collection covers registered per-user fonts.
        // Exclude downloadable fonts that are not installed on this machine.
        // Bitmap .FON fonts (e.g. the stock raster Fixedsys) are invisible to
        // DirectWrite either way: it only reads TrueType/OpenType files.
        if let Some(collection) = unsafe { system_collection(&factory, refresh) }? {
            faces.extend(collect(&collection));
        }
        // DirectWrite enumerates via the font registry, so font files copied
        // into the per-user directory without registering (no HKCU entry)
        // are invisible to the calls above; scan the directory directly.
        faces.extend(unsafe { user_dir_faces(&factory) });
        Ok(faces)
    }

    /// Families from `%LOCALAPPDATA%\Microsoft\Windows\Fonts` files, registered
    /// or not, via a font set built from the files on disk.
    unsafe fn user_dir_collection(factory: &IDWriteFactory) -> Option<IDWriteFontCollection> {
        let local_app_data = std::env::var_os("LOCALAPPDATA")?;
        let dir = std::path::Path::new(&local_app_data).join(r"Microsoft\Windows\Fonts");
        let entries = std::fs::read_dir(&dir).ok()?;
        let files: Vec<_> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                matches!(
                    p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
                    Some("ttf" | "otf" | "ttc" | "otc")
                )
            })
            .collect();
        unsafe { file_collection(factory, &files) }
    }

    unsafe fn user_dir_faces(factory: &IDWriteFactory) -> Vec<(String, bool)> {
        unsafe { user_dir_collection(factory) }.map(|c| collect(&c)).unwrap_or_default()
    }

    unsafe fn file_collection(factory: &IDWriteFactory, files: &[std::path::PathBuf]) -> Option<IDWriteFontCollection> {
        if files.is_empty() {
            return None;
        }
        let factory3 = factory.cast::<IDWriteFactory3>().ok()?;
        let factory5 = factory.cast::<IDWriteFactory5>().ok()?;
        let builder = unsafe { factory5.CreateFontSetBuilder() }.ok()?;
        for path in files {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            // SAFETY: wide is a valid NUL-terminated string for the calls.
            let Ok(file) = (unsafe { factory.CreateFontFileReference(PCWSTR(wide.as_ptr()), None) }) else {
                continue;
            };
            let _ = unsafe { builder.AddFontFile(&file) };
        }
        let set = unsafe { builder.CreateFontSet() }.ok()?;
        unsafe { factory3.CreateFontCollectionFromFontSet(&set) }.ok().map(Into::into)
    }

    fn collect(collection: &IDWriteFontCollection) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        for i in 0..unsafe { collection.GetFontFamilyCount() } {
            let Ok(family) = (unsafe { collection.GetFontFamily(i) }) else {
                continue;
            };
            let Some(name) = unsafe { family.GetFamilyNames() }.ok().and_then(|n| unsafe { english(&n) }) else {
                continue;
            };
            out.push((name, unsafe { family_is_mono(&family) }));
        }
        out
    }

    /// A family is monospaced when any face reports fixed pitch, PANOSE
    /// proportion 9, or uniform glyph advances; probing every face matches
    /// `normalize`'s any-face merge (macOS and Linux already flag every face,
    /// not just the regular one).
    unsafe fn family_is_mono(family: &IDWriteFontFamily) -> bool {
        (0..unsafe { family.GetFontCount() }).any(|i| {
            let Ok(font) = (unsafe { family.GetFont(i) }) else {
                return false;
            };
            if let Ok(font1) = font.cast::<IDWriteFont1>() {
                let is_monospaced = unsafe { font1.IsMonospacedFont() }.as_bool();
                // The proportion byte is defined for text/display fonts only.
                let panose = unsafe { font1.GetPanose().values };
                let panose_proportion = if panose[0] == 2 { panose[3] } else { 0 };
                if super::face_is_mono(is_monospaced, panose_proportion, false) {
                    return true;
                }
            }
            unsafe { advances_equal(&font) }
        })
    }

    /// Some monospaced fonts carry no fixed-pitch metadata at all (bitmap-style
    /// TTFs like Fixedsys Excelsior): compare the advance widths of 'i' and
    /// 'W'. Dual-width CJK monospace fonts pass too (both half-width).
    unsafe fn advances_equal(font: &IDWriteFont) -> bool {
        let Ok(face) = (unsafe { font.CreateFontFace() }) else {
            return false;
        };
        let Ok(face1) = face.cast::<IDWriteFontFace1>() else {
            return false;
        };
        let codepoints = ['i' as u32, 'W' as u32];
        let mut indices = [0u16; 2];
        if unsafe { face.GetGlyphIndices(codepoints.as_ptr(), 2, indices.as_mut_ptr()) }.is_err()
            || indices.contains(&0)
        {
            return false;
        }
        let mut advances = [0i32; 2];
        unsafe { face1.GetDesignGlyphAdvances(2, indices.as_ptr(), advances.as_mut_ptr(), false) }.is_ok()
            && advances[0] > 0
            && advances[0] == advances[1]
    }

    unsafe fn english(names: &IDWriteLocalizedStrings) -> Option<String> {
        let mut index = 0u32;
        let mut exists = BOOL(0);
        unsafe { names.FindLocaleName(w!("en-us"), &mut index, &mut exists) }.ok()?;
        if !exists.as_bool() {
            index = 0;
        }
        let len = unsafe { names.GetStringLength(index) }.ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        unsafe { names.GetString(index, &mut buf) }.ok()?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    /// fontconfig's view, which WebKitGTK resolves names with. Empty when
    /// `fc-list` isn't installed.
    pub(crate) fn list(_refresh: bool) -> Vec<(String, bool)> {
        Command::new("fc-list")
            .args(["-f", "%{family[0]}\t%{spacing}\n"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| super::parse_fc_list(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    }

    pub(crate) fn user_faces() -> Vec<super::UserFace> {
        let mut roots = vec![PathBuf::from("/usr/local/share/fonts"), PathBuf::from("/usr/share/fonts")];
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            roots.push(PathBuf::from(xdg).join("fonts"));
        } else if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local/share/fonts"));
        }
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".fonts"));
        }
        let roots: Vec<_> = roots.into_iter().filter_map(|r| r.canonicalize().ok()).collect();
        if roots.is_empty() {
            return Vec::new();
        }
        Command::new("fc-list")
            .args(["-f", "%{family[0]}\t%{file}\t%{weight}\t%{slant}\n"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| super::parse_fc_faces(&String::from_utf8_lossy(&o.stdout), &roots))
            .unwrap_or_default()
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub(crate) fn list(_refresh: bool) -> Vec<(String, bool)> {
        Vec::new()
    }

    pub(crate) fn user_faces() -> Vec<super::UserFace> {
        Vec::new()
    }
}

