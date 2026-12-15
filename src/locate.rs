//! Locate exact function body bytes using the same names as captured edits.
pub(crate) use crate::lang::rust::locate::functions;
pub use crate::lang::rust::locate::functions_named;
use anyhow::Result;
use std::ops::Range;

#[derive(Debug, Clone)]
pub struct Located {
    pub name: String,
    pub line: usize,
    pub body: Range<usize>,
}

impl Located {
    pub(crate) fn matches(&self, fqn: &str) -> bool {
        fqn == self.name || fqn.ends_with(&format!(".{}", self.name))
    }
    pub(crate) fn matches_for(&self, fqn: &str, language: crate::lang::Language) -> bool {
        if language == crate::lang::Language::Swift {
            fqn == self.name
        } else if language == crate::lang::Language::Go {
            fqn == self.name
                || fqn
                    .strip_suffix(&self.name)
                    .is_some_and(|p| p.ends_with("::"))
        } else {
            self.matches(fqn)
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LanguageLocator<'a> {
    pub language: crate::lang::Language,
    pub helper: Option<&'a crate::lang::go::helper::GoHelper>,
    pub session: Option<&'a std::path::Path>,
}

impl LanguageLocator<'_> {
    pub fn functions(&self, source: &str) -> Result<Vec<Located>> {
        match self.language {
            crate::lang::Language::Rust => functions(source),
            crate::lang::Language::Swift => {
                let session = self
                    .session
                    .ok_or_else(|| anyhow::anyhow!("missing Swift syntax session"))?;
                let functions = crate::lang::swift::syntax::scan(session, source)?;
                anyhow::ensure!(
                    functions
                        .iter()
                        .all(|f| f.dropped.as_deref() != Some("invalid syntax")),
                    "invalid Swift syntax"
                );
                Ok(functions
                    .into_iter()
                    .map(|f| Located {
                        name: f.name,
                        line: f.start_line,
                        body: f.body_start_byte..f.body_end_byte,
                    })
                    .collect())
            }
            crate::lang::Language::Go => self
                .helper
                .ok_or_else(|| anyhow::anyhow!("missing Go helper"))?
                .locate_all(source),
        }
    }

    pub fn named(&self, source: &str, fqn: &str) -> Result<Vec<Located>> {
        match self.language {
            crate::lang::Language::Rust => functions_named(source, fqn),
            crate::lang::Language::Swift => Ok(self
                .functions(source)?
                .into_iter()
                .filter(|f| f.matches_for(fqn, self.language))
                .collect()),
            crate::lang::Language::Go => self
                .helper
                .ok_or_else(|| anyhow::anyhow!("missing Go helper"))?
                .locate(source, fqn),
        }
    }
}
