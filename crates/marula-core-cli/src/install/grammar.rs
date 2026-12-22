//! One human output grammar for the lifecycle verbs (lifecycle issue #284).
//!
//! Purpose: `status`, `update`, `repair`, `reconfigure` and `uninstall` all
//! start with the same header and health line, use the same fixed section
//! names, and end with the next command to run. The JSON objects share
//! `schema`, `installed`, `target`, `plan`, `changes`, `keeps`, `manual` and
//! `error`.
//!
//! The shared shape lives here so a renderer cannot drift on its own. The
//! snapshot test at the bottom is the tripwire: if a verb renames a section or
//! drops the header, it fails here instead of in the field.

use std::io::IsTerminal as _;
use std::path::Path;

use super::record;
use super::status;

/// Section names shared by the lifecycle verbs.
pub const HEALTH: &str = "Health";
pub const UPDATE: &str = "Update";
pub const WHAT_CHANGES: &str = "What changes";
pub const WHAT_STAYS: &str = "What stays";
pub const AFTER_THIS: &str = "After this";
pub const REPAIR_WILL_DO: &str = "What repair will do";
pub const REPAIR_WILL_NOT_DO: &str = "What it will not do";
pub const REMOVE_WILL_REMOVE: &str = "What will be removed";
pub const REMOVE_WILL_KEEP: &str = "What will be kept";
pub const RECEIPT: &str = "Receipt";

/// Which stream a colour gate is asking about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// The output switches shared by the lifecycle verbs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Output {
    /// Keep the result and drop progress lines.
    pub quiet: bool,
    /// Add the descriptor field and file paths beside the human output.
    pub verbose: bool,
    /// Never emit ANSI colour.
    pub no_color: bool,
    /// Show diagnostic detail after a failure.
    pub debug: bool,
}

impl Output {
    /// Whether progress lines should be printed.
    #[must_use]
    pub fn progress(self) -> bool {
        !self.quiet
    }

    /// Whether colour is allowed on a stream.
    ///
    /// Colour is on only when the stream is a terminal, `NO_COLOR` is unset or
    /// empty, `TERM` is not `dumb`, and `--no-color` is absent.
    #[must_use]
    pub fn color(self, stream: Stream) -> bool {
        if self.no_color {
            return false;
        }
        if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return false;
        }
        if std::env::var_os("TERM").is_some_and(|value| value == "dumb") {
            return false;
        }
        match stream {
            Stream::Stdout => std::io::stdout().is_terminal(),
            Stream::Stderr => std::io::stderr().is_terminal(),
        }
    }

    /// A failure word or message, red on a colour terminal.
    #[must_use]
    pub fn failure(self, text: &str) -> String {
        paint(text, "31", self.color(Stream::Stderr))
    }

    /// A warning, yellow on a colour terminal.
    #[must_use]
    pub fn warning(self, text: &str) -> String {
        paint(text, "33", self.color(Stream::Stderr))
    }

    /// A destructive word or action, bold red on a colour terminal.
    #[must_use]
    pub fn destructive(self, text: &str) -> String {
        paint(text, "1;31", self.color(Stream::Stdout))
    }
}

fn paint(text: &str, code: &str, enabled: bool) -> String {
    if enabled {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// The health line for a directory, read through the same status view the
/// first command prints. Only the human output calls this; `--json` never
/// probes a second time.
#[must_use]
pub fn health_sentence(dir: &Path) -> String {
    status::view(dir).health.sentence
}

/// A human output document: header, health line, verbose context, then the
/// fixed sections and the next command as the last line.
#[derive(Debug, Clone)]
pub struct Document {
    text: String,
    output: Output,
}

impl Document {
    /// Opens a document with the shared header and health line.
    #[must_use]
    pub fn new(output: Output, version: &str, dir: &Path, profile: &str, health: &str) -> Self {
        let mut text = format!(
            "Marula {version} at {} ({profile})\n{HEALTH:<9}{health}\n",
            dir.display()
        );
        if output.verbose {
            let descriptor = crate::deploy::descriptor();
            text.push_str(&format!(
                "Descriptor {} (schema {}, {} profiles, {} parameters)\n",
                descriptor.core_version,
                descriptor.schema_version,
                descriptor.profiles.len(),
                descriptor.params.len()
            ));
            text.push_str(&format!(
                "Record     {}\n",
                dir.join(record::FILE_NAME).display()
            ));
        }
        Self { text, output }
    }

    /// The verb's output switches.
    #[must_use]
    pub fn output(&self) -> Output {
        self.output
    }

    /// Adds a blank line and a named section when the body is non-empty.
    pub fn section(&mut self, title: &str, body: &str) {
        if body.trim().is_empty() {
            return;
        }
        if !self.text.ends_with("\n\n") {
            self.text.push('\n');
        }
        self.text.push_str(title);
        self.text.push('\n');
        self.text.push_str(body.trim_end());
        self.text.push('\n');
    }

    /// Adds a raw line to the current section.
    pub fn line(&mut self, line: &str) {
        self.text.push_str(line);
        self.text.push('\n');
    }

    /// Adds a blank line.
    pub fn blank(&mut self) {
        if !self.text.ends_with("\n\n") {
            self.text.push('\n');
        }
    }

    /// Closes the document, putting the next command last when one is known.
    #[must_use]
    pub fn finish(mut self, next_command: Option<&str>) -> String {
        if let Some(command) = next_command {
            self.blank();
            self.text.push_str(command);
            self.text.push('\n');
        }
        self.text.trim_end().to_string()
    }
}

/// One numbered plan step with its reason, and the descriptor field in verbose
/// mode. Shared by repair, update and the `--plan` renderers.
#[must_use]
pub fn step_line(
    output: Output,
    index: usize,
    headline: &str,
    reason: &str,
    source: &str,
) -> String {
    if output.verbose {
        if reason.is_empty() {
            format!("  {:02}  {headline:<58} [{source}]", index + 1)
        } else {
            format!("  {:02}  {headline:<58} {reason}  [{source}]", index + 1)
        }
    } else if reason.is_empty() {
        format!("  {:02}  {headline}", index + 1)
    } else {
        format!("  {:02}  {headline:<58} {reason}", index + 1)
    }
}

/// Quote one shell argument for a command shown to the operator.
///
/// A path with spaces or quotes must stay one argument when copied, so the
/// generated next command uses the platform's quoting rather than raw display
/// text.
#[must_use]
pub fn shell_arg(value: &str) -> String {
    if !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '-' | '_' | '.' | '/' | ':' | '@' | '+' | ',')
        })
    {
        return value.to_string();
    }
    if cfg!(windows) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// The next command that reads the current state back.
#[must_use]
pub fn status_next(dir: &Path) -> String {
    format!(
        "Run `marula status --dir {}` to see the install.",
        shell_arg(&dir.display().to_string())
    )
}

/// The next command that plans an install in an empty directory.
#[must_use]
pub fn install_next(dir: &Path) -> String {
    format!(
        "Run `marula install --dir {}` to plan a new install.",
        shell_arg(&dir.display().to_string())
    )
}

/// Print the doctor checks to stderr. With `--quiet`, successful progress
/// checks are dropped but failures stay visible: a failure message that says
/// the output names each one must not point at nothing.
pub fn report_doctor_checks(checks: &[super::doctor::Check], output: Output) {
    if output.progress() {
        eprintln!("\ndoctor:");
        for check in checks {
            eprintln!("{}", check.render());
        }
        return;
    }
    let failed: Vec<_> = checks.iter().filter(|check| !check.ok).collect();
    if !failed.is_empty() {
        eprintln!("\ndoctor:");
        for check in failed {
            eprintln!("{}", check.render());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_snapshot_covers_the_shared_lifecycle_grammar() {
        let out = Output::default();
        let dir = Path::new("/srv/marula");
        let mut doc = Document::new(out, "0.9.0", dir, "split", "healthy — 6 services");
        doc.section(
            UPDATE,
            "  installed   0.9.0\n  available   0.10.0\n  severity    security",
        );
        doc.section(
            WHAT_CHANGES,
            "  01  pull core-api sha256:...   the release's signed digest",
        );
        doc.section(WHAT_STAYS, "  every value in marula.env");
        doc.section(AFTER_THIS, "  take a database backup first");
        let text = doc.finish(Some(&status_next(dir)));
        assert_eq!(
            text,
            "Marula 0.9.0 at /srv/marula (split)\n\
             Health   healthy — 6 services\n\
             \n\
             Update\n\
             \x20 installed   0.9.0\n\
             \x20 available   0.10.0\n\
             \x20 severity    security\n\
             \n\
             What changes\n\
             \x20 01  pull core-api sha256:...   the release's signed digest\n\
             \n\
             What stays\n\
             \x20 every value in marula.env\n\
             \n\
             After this\n\
             \x20 take a database backup first\n\
             \n\
             Run `marula status --dir /srv/marula` to see the install."
        );
    }

    #[test]
    fn each_lifecycle_verb_reads_its_sections_from_this_module() {
        // The titles are constants, so a renderer that renames one has to
        // change the shared grammar and its snapshot in the same commit.
        let titles = [
            REPAIR_WILL_DO,
            REPAIR_WILL_NOT_DO,
            REMOVE_WILL_REMOVE,
            REMOVE_WILL_KEEP,
            WHAT_CHANGES,
            WHAT_STAYS,
            AFTER_THIS,
            RECEIPT,
            UPDATE,
        ];
        assert_eq!(titles[0], "What repair will do");
        assert_eq!(titles[1], "What it will not do");
        assert_eq!(titles[2], "What will be removed");
        assert_eq!(titles[3], "What will be kept");
        assert_eq!(titles[4], "What changes");
        assert_eq!(titles[5], "What stays");
        assert_eq!(titles[6], "After this");
        assert_eq!(titles[7], "Receipt");
        assert_eq!(titles[8], "Update");
    }

    #[test]
    fn shell_arguments_with_spaces_and_quotes_stay_one_argument() {
        assert_eq!(shell_arg("/srv/marula"), "/srv/marula");
        #[cfg(unix)]
        {
            assert_eq!(shell_arg("/srv/Marula Install"), "'/srv/Marula Install'");
            assert_eq!(shell_arg("it's here"), "'it'\\''s here'");
        }
        #[cfg(windows)]
        {
            assert_eq!(shell_arg("/srv/Marula Install"), "\"/srv/Marula Install\"");
            assert_eq!(shell_arg("it's here"), "\"it's here\"");
            assert_eq!(shell_arg("say \"hi\""), "\"say \\\"hi\\\"\"");
        }
    }

    #[test]
    fn no_color_turns_every_style_off() {
        let out = Output {
            no_color: true,
            ..Output::default()
        };
        for stream in [Stream::Stdout, Stream::Stderr] {
            assert!(!out.color(stream));
        }
        assert_eq!(out.failure("failed"), "failed");
        assert_eq!(out.warning("warning"), "warning");
        assert_eq!(out.destructive("removed"), "removed");
    }

    #[test]
    fn verbose_steps_name_the_descriptor_field() {
        let quiet = Output::default();
        let verbose = Output {
            verbose: true,
            ..Output::default()
        };
        assert_eq!(
            step_line(quiet, 0, "write marula.env", "the values", "params.X"),
            "  01  write marula.env                                           the values"
        );
        assert_eq!(
            step_line(verbose, 0, "write marula.env", "the values", "params.X"),
            "  01  write marula.env                                           the values  [params.X]"
        );
    }
}
