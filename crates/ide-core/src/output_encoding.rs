//! Makes the output of JVM and Python processes match the encoding the IDE decodes.
//!
//! On Windows both write piped output in the ANSI code page (GBK on a Chinese
//! system: `System.out.println`, `javac` errors, Maven / Gradle logs, `print`), while
//! the console decodes the configured encoding (UTF-8 by default). They are told
//! which one to use:
//! - `java`: `stdout.encoding` / `stderr.encoding` (JDK 19+) and their `sun.*`
//!   forerunners (JDK 8–18) on the command line, plus `file.encoding=UTF-8` for a
//!   UTF-8 console, the default charset of JDK 18+, which logging frameworks' console
//!   appenders write in on older JDKs too.
//! - Build tools and launcher scripts (Maven, Gradle, sbt, …): standard stream encoding
//!   properties in `JAVA_TOOL_OPTIONS`, the one variable every JVM reads, so the JVMs
//!   they fork get them too (`spring-boot:run`, Surefire, `bootRun`, test workers).
//!   Each JVM then reports "Picked up JAVA_TOOL_OPTIONS: …" on stderr (which a build tool
//!   may copy to its stdout); that line is hidden again ([`NoticeFilter`]). `file.encoding` is left alone there: it would change
//!   how a build reads sources that declare no encoding. The application JVMs a build
//!   forks get `file.encoding=UTF-8` for a UTF-8 console instead, through the build's own
//!   options: `-Dspring-boot.run.jvmArguments` for Maven `spring-boot:run`, an init script
//!   ([`GRADLE_FILE_ENCODING_SCRIPT`]) for Gradle `JavaExec` tasks (`bootRun`, `run`).
//! - Python: `PYTHONIOENCODING`.

use std::collections::BTreeMap;

/// Removes ANSI escape sequences (colour, cursor movement).
pub fn strip_ansi(s: &str) -> String {
    if !s.contains('\u{1b}') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() || c == '~' {
                    break;
                }
            }
        } else {
            chars.next();
        }
    }
    out
}

/// Decodes complete lines or collected output from IDE-managed tools, preferring UTF-8.
/// Windows launcher/native diagnostics fall back to the system ANSI code page.
/// Callers must buffer incomplete lines so multibyte characters are never split.
/// Run consoles and protocol streams have their own encoding contracts.
pub fn decode_tool_output(bytes: &[u8]) -> String {
    decode_tool_output_with_code_pages(bytes, ansi_code_page(), None)
}

/// Decodes tool diagnostics that can come from a console launcher such as `cmd.exe`.
/// Prefers UTF-8, then the OEM code page Windows console programs use, then ANSI.
pub fn decode_console_tool_output(bytes: &[u8]) -> String {
    decode_tool_output_with_code_pages(bytes, ansi_code_page(), console_code_page())
}

fn ansi_code_page() -> u32 {
    #[cfg(windows)]
    // SAFETY: GetACP is an argument-less query with no preconditions.
    return unsafe { windows_sys::Win32::Globalization::GetACP() };
    #[cfg(not(windows))]
    65001
}

fn decode_tool_output_with_code_pages(bytes: &[u8], code_page: u32, console_page: Option<u32>) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let encoding = encoding_for_code_page(code_page).unwrap_or(encoding_rs::UTF_8);
    let console_page = console_page.filter(|&page| page != code_page);
    // Collected output can mix UTF-8 JVM lines with native launcher diagnostics.
    let mut text = String::new();
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        match std::str::from_utf8(line) {
            Ok(line) => text.push_str(line),
            Err(_) => {
                if let Some(decoded) = console_page.and_then(|page| decode_console_line(line, page)) {
                    text.push_str(&decoded);
                } else {
                    text.push_str(&encoding.decode_without_bom_handling(line).0);
                }
            }
        }
    }
    text
}

fn decode_console_line(bytes: &[u8], page: u32) -> Option<std::borrow::Cow<'_, str>> {
    if let Some(encoding) = encoding_for_code_page(page) {
        return encoding.decode_without_bom_handling_and_without_replacement(bytes);
    }
    #[cfg(windows)]
    return decode_windows_code_page(bytes, page, windows_sys::Win32::Globalization::MB_ERR_INVALID_CHARS)
        .map(std::borrow::Cow::Owned);
    #[cfg(not(windows))]
    None
}

/// The `encoding_rs` encoding of a Windows code page, when it has one.
pub fn encoding_for_code_page(cp: u32) -> Option<&'static encoding_rs::Encoding> {
    Some(match cp {
        65001 => encoding_rs::UTF_8,
        936 => encoding_rs::GBK,
        54936 => encoding_rs::GB18030,
        950 => encoding_rs::BIG5,
        932 => encoding_rs::SHIFT_JIS,
        949 => encoding_rs::EUC_KR,
        866 => encoding_rs::IBM866,
        874 => encoding_rs::WINDOWS_874,
        1250 => encoding_rs::WINDOWS_1250,
        1251 => encoding_rs::WINDOWS_1251,
        1252 => encoding_rs::WINDOWS_1252,
        1253 => encoding_rs::WINDOWS_1253,
        1254 => encoding_rs::WINDOWS_1254,
        1255 => encoding_rs::WINDOWS_1255,
        1256 => encoding_rs::WINDOWS_1256,
        1257 => encoding_rs::WINDOWS_1257,
        1258 => encoding_rs::WINDOWS_1258,
        20866 => encoding_rs::KOI8_R,
        21866 => encoding_rs::KOI8_U,
        _ => return None,
    })
}

/// The code page Windows console programs write to a pipe in: the OEM code page (GBK on a
/// Chinese system, Shift_JIS on a Japanese one, EUC-KR on a Korean one, 437 / 850 / 866…
/// elsewhere). `None` when it is UTF-8 (Windows' "Use Unicode UTF-8" option) or off Windows.
pub fn console_code_page() -> Option<u32> {
    #[cfg(windows)]
    {
        // SAFETY: GetOEMCP is an argument-less query with no preconditions.
        let cp = unsafe { windows_sys::Win32::Globalization::GetOEMCP() };
        (cp != 65001).then_some(cp)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Whether every character of code page `cp` is one byte, so text in it can be decoded
/// piece by piece.
#[cfg(windows)]
pub fn is_single_byte_code_page(cp: u32) -> bool {
    use windows_sys::Win32::Globalization::{CPINFO, GetCPInfo};
    // SAFETY: CPINFO is plain data, which GetCPInfo fills in.
    unsafe {
        let mut info: CPINFO = std::mem::zeroed();
        GetCPInfo(cp, &mut info) != 0 && info.MaxCharSize == 1
    }
}

/// `bytes` in code page `cp`, decoded by Windows (for the code pages `encoding_rs` lacks,
/// like the OEM pages 437, 850 or 852).
#[cfg(windows)]
pub fn decode_code_page(bytes: &[u8], cp: u32) -> String {
    decode_windows_code_page(bytes, cp, 0).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(windows)]
fn decode_windows_code_page(bytes: &[u8], cp: u32, flags: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;
    let len = i32::try_from(bytes.len()).ok()?;
    if len == 0 {
        return Some(String::new());
    }
    // SAFETY: `bytes` holds `len` bytes; no output buffer asks for the length needed.
    let needed = unsafe { MultiByteToWideChar(cp, flags, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` holds `needed` units.
    let written = unsafe { MultiByteToWideChar(cp, flags, bytes.as_ptr(), len, wide.as_mut_ptr(), needed) };
    (written > 0).then(|| String::from_utf16_lossy(&wide[..written as usize]))
}

const STREAM_PROPERTIES: &[&str] = &["stdout.encoding", "stderr.encoding"];
const STD_PROPERTIES: &[&str] =
    &[STREAM_PROPERTIES[0], STREAM_PROPERTIES[1], "sun.stdout.encoding", "sun.stderr.encoding"];
const FILE_ENCODING: &str = "file.encoding";
const TOOL_OPTIONS: &str = "JAVA_TOOL_OPTIONS";
const SPRING_BOOT_JVM_ARGS: &str = "-Dspring-boot.run.jvmArguments=";

/// Build tools and launcher scripts that run on (and may fork) JVMs.
const JVM_TOOLS: &[&str] = &["sbt", "ant", "kotlin", "kotlinc", "groovy", "scala", "jbang"];
const MAVEN: &[&str] = &["mvn", "mvnw", "mvnd"];
const GRADLE: &[&str] = &["gradle", "gradlew"];

/// Gradle init script giving the `JavaExec` tasks (`bootRun`, `run`, custom ones) a UTF-8
/// default charset before the build configures them, so the build can override it.
/// Gradle's own JVM and the compiler's source encoding are untouched.
pub const GRADLE_FILE_ENCODING_SCRIPT: &str = "\
// Written by Rebasing: a UTF-8 default charset for applications run by Gradle, as the Run console decodes UTF-8.
import org.gradle.util.GradleVersion
// `configureEach` (lazy) is Gradle 4.9+; older ones configure each task as it is added.
def each = { tasks, Closure action -> GradleVersion.current() >= GradleVersion.version('4.9') ? tasks.configureEach(action) : tasks.all(action) }
// Isolated Projects forbids reading other projects (`allprojects`, `projectsEvaluated`): there
// (Gradle 8.8+) each project is configured on its own instead. Its `BuildFeatures` (8.5+) is
// only injected, so a class compiled here reads it.
def isolated = false
// When that fails, the build is treated as one without Isolated Projects.
if (GradleVersion.current() >= GradleVersion.version('8.8')) try {
    def features = new GroovyClassLoader(Gradle.classLoader).parseClass('''
        abstract class OpenideaIsolatedProjects implements org.gradle.api.Plugin<org.gradle.api.invocation.Gradle> {
            @javax.inject.Inject abstract org.gradle.api.configuration.BuildFeatures getFeatures()
            boolean active
            void apply(org.gradle.api.invocation.Gradle gradle) { active = features.isolatedProjects.active.getOrElse(false) }
        }''')
    gradle.pluginManager.apply(features)
    isolated = gradle.plugins.getPlugin(features).active
} catch (Throwable ignored) {}
def eachProject = { Closure action -> isolated ? gradle.lifecycle.beforeProject(action) : allprojects(action) }
eachProject { p ->
    each(p.tasks.withType(JavaExec)) { t -> t.defaultCharacterEncoding = 'UTF-8' }
}
";

/// What a launch needs: `-D` options to put first on a `java` command line,
/// environment variables to set, and the notice line its JVMs print because of them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EncodingFix {
    pub java_args: Vec<String>,
    /// The build tool's arguments, rewritten to pass options to the JVM it forks.
    pub args: Option<Vec<String>>,
    /// Gradle: pass [`GRADLE_FILE_ENCODING_SCRIPT`] with `--init-script`.
    pub gradle_init_script: bool,
    pub env: Vec<(String, String)>,
    /// "Picked up JAVA_TOOL_OPTIONS: …" for a variable set here alone, to drop from the output.
    pub notice: Option<String>,
}

pub fn is_utf8(encoding: &str) -> bool {
    matches!(encoding.trim().to_ascii_lowercase().replace('_', "-").as_str(), "utf-8" | "utf8")
}

/// File name of `command` without a Windows executable extension: `C:\jdk\bin\java.exe` → `java`.
fn program_name(command: &str) -> String {
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat"] {
        if let Some(stem) = name.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    name
}

fn sets(text: &str, properties: &[&str]) -> bool {
    properties.iter().any(|p| text.contains(&format!("-D{p}=")))
}

fn options(properties: &[&str], encoding: &str) -> Vec<String> {
    properties.iter().map(|p| format!("-D{p}={encoding}")).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Java,
    Maven,
    Gradle,
    JvmTool,
    Python,
    Other,
}

fn kind(program: &str) -> Kind {
    let name = program_name(program);
    if name == "java" || name == "javaw" {
        Kind::Java
    } else if MAVEN.contains(&name.as_str()) {
        Kind::Maven
    } else if GRADLE.contains(&name.as_str()) {
        Kind::Gradle
    } else if JVM_TOOLS.contains(&name.as_str()) {
        Kind::JvmTool
    } else if is_python(&name) {
        Kind::Python
    } else {
        Kind::Other
    }
}

/// The options for a launch of `program` (`args`, environment `vars` over the
/// `inherited` one) whose output is decoded as `encoding`; nothing when the
/// process already writes it (UTF-8 off Windows) or the user chose the options.
pub fn fix(
    program: &str,
    args: &[String],
    vars: &BTreeMap<String, String>,
    inherited: impl Fn(&str) -> Option<String>,
    encoding: &str,
    windows: bool,
) -> EncodingFix {
    fix_kind(kind(program), Some(args), vars, inherited, encoding, windows)
}

/// [`fix`] for a command line run by the shell (`cmd /C "mvn spring-boot:run"`), whose
/// arguments cannot be changed: its first word decides, and only variables are set.
pub fn fix_command_line(
    line: &str,
    vars: &BTreeMap<String, String>,
    inherited: impl Fn(&str) -> Option<String>,
    encoding: &str,
    windows: bool,
) -> EncodingFix {
    let line = line.trim_start();
    let first = match line.chars().next() {
        Some(q @ ('"' | '\'')) => line[1..].split(q).next(),
        _ => line.split(char::is_whitespace).next(),
    }
    .unwrap_or_default();
    fix_kind(kind(first), None, vars, inherited, encoding, windows)
}

fn fix_kind(
    kind: Kind,
    args: Option<&[String]>,
    vars: &BTreeMap<String, String>,
    inherited: impl Fn(&str) -> Option<String>,
    encoding: &str,
    windows: bool,
) -> EncodingFix {
    let encoding = encoding.trim();
    let mut out = EncodingFix::default();
    if encoding.is_empty() || (!windows && is_utf8(encoding)) {
        return out;
    }
    let current = |key: &str| vars.get(key).cloned().or_else(|| inherited(key)).unwrap_or_default();
    let tool_options = current(TOOL_OPTIONS);
    match (kind, args) {
        (Kind::Java, Some(args)) => {
            let java_options = format!("{} {tool_options}", current("JDK_JAVA_OPTIONS"));
            let chosen =
                |properties: &[&str]| args.iter().any(|a| sets(a, properties)) || sets(&java_options, properties);
            if !chosen(STD_PROPERTIES) {
                out.java_args = options(STD_PROPERTIES, encoding);
            }
            if is_utf8(encoding) && !chosen(&[FILE_ENCODING]) {
                out.java_args.push(format!("-D{FILE_ENCODING}=UTF-8"));
            }
        }
        (Kind::Java | Kind::Maven | Kind::Gradle | Kind::JvmTool, _) => {
            if let Some(args) = args
                && is_utf8(encoding)
                && !sets(&tool_options, &[FILE_ENCODING])
            {
                match kind {
                    Kind::Maven => out.args = spring_boot_file_encoding(args),
                    Kind::Gradle => out.gradle_init_script = true,
                    _ => {}
                }
            }
            if !sets(&tool_options, STD_PROPERTIES) {
                // On JDK 17 setting both sun.* streams can change when the JVM resolves its
                // default charset, changing how javac reads sources without an explicit encoding.
                // UTF-8 consoles already accept native output from older build JVMs on Windows.
                let properties = if matches!(kind, Kind::Maven | Kind::Gradle) && is_utf8(encoding) {
                    STREAM_PROPERTIES
                } else {
                    STD_PROPERTIES
                };
                let added = options(properties, encoding).join(" ");
                let value = match tool_options.trim() {
                    "" => {
                        out.notice = Some(format!("Picked up {TOOL_OPTIONS}: {added}"));
                        added
                    }
                    own => format!("{own} {added}"),
                };
                out.env.push((TOOL_OPTIONS.to_owned(), value));
            }
        }
        (Kind::Python, _) if current("PYTHONIOENCODING").trim().is_empty() => {
            out.env.push(("PYTHONIOENCODING".to_owned(), encoding.to_owned()));
        }
        _ => {}
    }
    out
}

fn spring_boot_file_encoding(args: &[String]) -> Option<Vec<String>> {
    if !args.iter().any(|a| a == "spring-boot:run" || (a.contains(":spring-boot-maven-plugin:") && a.ends_with(":run")))
    {
        return None;
    }
    let option = format!("-D{FILE_ENCODING}=UTF-8");
    let mut out = args.to_vec();
    match out.iter_mut().rfind(|a| a.starts_with(SPRING_BOOT_JVM_ARGS)) {
        Some(own) if sets(own, &[FILE_ENCODING]) => return None,
        Some(own) => {
            if own.len() > SPRING_BOOT_JVM_ARGS.len() {
                own.push(' ');
            }
            own.push_str(&option);
        }
        None => out.push(format!("{SPRING_BOOT_JVM_ARGS}{option}")),
    }
    Some(out)
}

/// `vmArgs` of a launch by java-debug, which decodes the JVM's output as `encoding`
/// (its launch attribute; when unset, the default charset of the jdtls JVM, see
/// [`java_debug_encoding`]). java-debug sets `file.encoding` only when that attribute
/// is nonblank; use the same defaults and user overrides as [`fix`].
pub fn java_debug_vm_args(
    vm_args: &str,
    vars: &BTreeMap<String, String>,
    inherited: impl Fn(&str) -> Option<String>,
    encoding: Option<&str>,
    windows: bool,
) -> Option<String> {
    let encoding = encoding.map(str::trim).filter(|e| !e.is_empty()).unwrap_or("UTF-8");
    let added = fix_kind(Kind::Java, Some(&[vm_args.to_owned()]), vars, inherited, encoding, windows).java_args;
    if added.is_empty() {
        return None;
    }
    let added = added.join(" ");
    Some(match vm_args.trim() {
        "" => added,
        own => format!("{own} {added}"),
    })
}

/// The `encoding` attribute for a java-debug launch whose `vm_args` (with
/// [`java_debug_vm_args`] applied) and Java options in the environment give
/// `file.encoding` and every standard stream property the same charset; `None` when they
/// don't. Without the attribute java-debug decodes the debuggee's output in the default
/// charset of the jdtls JVM, which need not be the one the debuggee writes. With it,
/// java-debug appends `-Dfile.encoding=<encoding>`, which then changes nothing.
pub fn java_debug_encoding(
    vm_args: &str,
    vars: &BTreeMap<String, String>,
    inherited: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let current = |key: &str| vars.get(key).cloned().or_else(|| inherited(key)).unwrap_or_default();
    // The JVM reads JAVA_TOOL_OPTIONS, then JDK_JAVA_OPTIONS, then the command line; the last value wins.
    let text = format!("{} {} {vm_args}", current(TOOL_OPTIONS), current("JDK_JAVA_OPTIONS"));
    let value = |property: &str| {
        let prefix = format!("-D{property}=");
        text.split_whitespace().filter_map(|a| a.trim_matches('"').strip_prefix(prefix.as_str())).next_back()
    };
    let file = value(FILE_ENCODING).filter(|v| !v.is_empty())?;
    let same = |v: &str| v.eq_ignore_ascii_case(file) || (is_utf8(v) && is_utf8(file));
    STD_PROPERTIES.iter().all(|p| value(p).is_some_and(same)).then(|| file.to_owned())
}

/// The UTF-8 stream options java-analyzer's debugger puts on the command line of a JVM whose
/// `vm_args` (one line) leave them out, space-separated.
pub fn java_analyzer_options(vm_args: &str) -> String {
    let own = |property: &str| vm_args.split_whitespace().any(|a| a.starts_with(&format!("-D{property}=")));
    STD_PROPERTIES.iter().filter(|p| !own(p)).map(|p| format!("-D{p}=UTF-8")).collect::<Vec<_>>().join(" ")
}

/// `python`, `python3`, `python3.12`, `py`, and the runners that start one.
fn is_python(name: &str) -> bool {
    name == "python"
        || name == "py"
        || name.strip_prefix("python").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
        || matches!(name, "uv" | "poetry" | "pdm" | "pytest" | "pipenv")
}

/// Drops whole lines equal to `notice` from a stream of decoded text (the
/// [`EncodingFix::notice`] each JVM prints), passing everything else through.
/// The start of a line is held back only while it can still become the notice.
#[derive(Debug)]
pub struct NoticeFilter {
    notice: String,
    held: String,
    at_line_start: bool,
}

impl NoticeFilter {
    pub fn new(notice: String) -> Self {
        Self { notice, held: String::new(), at_line_start: true }
    }

    pub fn filter(&mut self, text: &str, out: &mut String) {
        for piece in text.split_inclusive('\n') {
            if !self.at_line_start && self.held.is_empty() {
                out.push_str(piece);
                self.at_line_start = piece.ends_with('\n');
                continue;
            }
            self.held.push_str(piece);
            if self.held.ends_with('\n') {
                if self.held.trim_end_matches(['\n', '\r']) != self.notice {
                    out.push_str(&self.held);
                }
                self.held.clear();
                self.at_line_start = true;
            } else if !self.could_be_notice() {
                out.push_str(&self.held);
                self.held.clear();
                self.at_line_start = false;
            }
        }
    }

    /// The held text is the start of the notice, or all of it before a `\r\n`.
    fn could_be_notice(&self) -> bool {
        match self.held.strip_suffix('\r') {
            Some(line) => line == self.notice,
            None => self.notice.starts_with(self.held.as_str()),
        }
    }

    /// The held-back start of a line, at the end of the stream.
    pub fn finish(&mut self) -> String {
        std::mem::take(&mut self.held)
    }
}

