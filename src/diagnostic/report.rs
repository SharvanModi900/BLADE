//! The report itself: one problem, and the ordered set a pass accumulates.
//!
//! Deterministic order is load-bearing, not cosmetic. `Diagnostics::finish` sorts by severity, then
//! location, then code, then message, so two runs over the same bytes produce byte-identical output.
//! A compiler whose error order shifts between runs makes snapshot testing, journaling of failures
//! and diffing "same app, new runtime version" impossible.

use std::fmt;

use crate::diagnostic::location::Loc;

/// How serious a diagnostic is. `Ord` is meaningful: errors dominate warnings.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// A single problem found while building or checking an application.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diagnostic {
    pub severity: Severity,
    /// Stable identifier; see the module comment. Never derive this from the message.
    pub code: &'static str,
    pub message: String,
    pub location: Loc,
    /// What to do about it. Populated whenever there is a concrete remedy.
    pub hint: Option<String>,
}

impl Diagnostic {
    pub fn error(code: &'static str, location: Loc, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, code, location, message)
    }

    pub fn warning(code: &'static str, location: Loc, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, code, location, message)
    }

    fn new(
        severity: Severity,
        code: &'static str,
        location: Loc,
        message: impl Into<String>,
    ) -> Self {
        Diagnostic {
            severity,
            code,
            message: message.into(),
            location,
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}[{}] {}: {}",
            self.severity.as_str(),
            self.code,
            self.location,
            self.message
        )?;
        if let Some(hint) = &self.hint {
            write!(f, "\n  help: {hint}")?;
        }
        Ok(())
    }
}

/// Ordered collection of diagnostics produced by one pass.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Diagnostics {
    items: Vec<Diagnostic>,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, diagnostic: Diagnostic) {
        self.items.push(diagnostic);
    }

    pub fn report(
        &mut self,
        severity: Severity,
        code: &'static str,
        location: Loc,
        message: impl Into<String>,
    ) {
        self.items
            .push(Diagnostic::new(severity, code, location, message));
    }

    pub fn error(&mut self, code: &'static str, location: Loc, message: impl Into<String>) {
        self.report(Severity::Error, code, location, message);
    }

    pub fn warning(&mut self, code: &'static str, location: Loc, message: impl Into<String>) {
        self.report(Severity::Warning, code, location, message);
    }

    /// Reports `code` once per location, keeping the first. A pass that walks a graph can otherwise
    /// reach the same root cause through several edges and shout about it repeatedly.
    pub fn error_once(&mut self, code: &'static str, location: Loc, message: impl Into<String>) {
        let message = message.into();
        let already = self
            .items
            .iter()
            .any(|item| item.code == code && item.location == location && item.message == message);
        if !already {
            self.report(Severity::Error, code, location, message);
        }
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    pub fn take(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.items)
    }

    pub fn extend(&mut self, other: impl IntoIterator<Item = Diagnostic>) {
        self.items.extend(other);
    }

    /// Sort into canonical emission order.
    pub fn finish(&mut self) {
        self.items.sort_by(|a, b| {
            a.severity
                .cmp(&b.severity)
                .reverse()
                .then(a.location.sort_key().cmp(&b.location.sort_key()))
                .then(a.code.cmp(b.code))
                .then(a.message.cmp(&b.message))
        });
    }

    /// Succeed only if no `Error` was reported. Warnings do not block activation, but a
    /// caller that wants strictness can inspect [`Diagnostics::items`].
    pub fn into_result<T>(self, value: T) -> Result<T, Failure> {
        let mut this = self;
        this.finish();
        if this.has_errors() {
            Err(Failure(this))
        } else {
            Ok(value)
        }
    }
}

/// A rejected application: the definition is not activatable as written.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Failure(pub Diagnostics);

impl Failure {
    pub fn single(diagnostic: Diagnostic) -> Self {
        Failure(Diagnostics {
            items: vec![diagnostic],
        })
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.0.items
    }

    pub fn into_diagnostics(self) -> Diagnostics {
        self.0
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let errors = self.0.error_count();
        write!(
            f,
            "application rejected: {errors} error{}",
            if errors == 1 { "" } else { "s" }
        )?;
        for d in self.0.items() {
            write!(f, "\n  {d}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::code;
    use crate::diagnostic::location::Key;

    #[test]
    fn ordering_is_by_severity_then_location() {
        let mut d = Diagnostics::new();
        d.warning(code::UNKNOWN_UNIT, Loc::field(["b"]), "warn");
        d.error(code::UNKNOWN_UNIT, Loc::field(["z"]), "later error");
        d.error(code::TYPE_MISMATCH, Loc::field(["a"]), "early error");
        d.finish();
        let order: Vec<&str> = d.items().iter().map(|i| i.message.as_str()).collect();
        assert_eq!(order, ["early error", "later error", "warn"]);
    }

    #[test]
    fn warnings_do_not_reject_but_errors_do() {
        let mut d = Diagnostics::new();
        d.warning(code::UNKNOWN_UNIT, Loc::Whole, "w");
        assert!(d.clone().into_result(7).is_ok());
        d.error(code::UNKNOWN_UNIT, Loc::Whole, "e");
        assert!(d.into_result(7).is_err());
    }

    #[test]
    fn the_same_cause_is_not_reported_twice() {
        let mut d = Diagnostics::new();
        let at = Loc::key(vec![Key::name("graph")]);
        d.error_once(code::DEP_CYCLE, at.clone(), "a -> b -> a");
        d.error_once(code::DEP_CYCLE, at.clone(), "a -> b -> a");
        d.error_once(code::DEP_CYCLE, at, "b -> a -> b");
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn a_diagnostic_prints_its_code_location_and_hint() {
        let d = Diagnostic::error(code::UNKNOWN_UNIT, Loc::field(["units"]), "no unit 'x'")
            .with_hint("declare the unit");
        assert_eq!(
            d.to_string(),
            "error[UAR200] units: no unit 'x'\n  help: declare the unit"
        );
    }
}
