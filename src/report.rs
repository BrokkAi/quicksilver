use crate::outcome::OutcomeCounts;
use crate::types::{Outcome, VerdictKind};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<crate::lang::Language>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_provenance: Option<crate::lang::GoProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_invocations: Option<u64>,
    #[serde(default)]
    pub cargo_profile: crate::cargo_profile::CargoProfile,
    /// The target triple the verdicts were measured on: a survivor on one
    /// platform can be killed on another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub outcomes: Vec<Outcome>,
    pub counts: CountReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountReport {
    pub caught: usize,
    #[serde(default)]
    pub caught_by_crash: usize,
    #[serde(default)]
    pub caught_by_timeout: usize,
    pub missed: usize,
    pub not_covered: usize,
    pub unviable: usize,
    pub errored: usize,
    pub timeout: usize,
    pub builds: usize,
    #[serde(default)]
    pub cargo_invocations: u64,
    pub total: usize,
}

impl From<&OutcomeCounts> for CountReport {
    fn from(c: &OutcomeCounts) -> Self {
        Self {
            caught: c.caught,
            caught_by_crash: c.caught_by_crash,
            caught_by_timeout: c.caught_by_timeout,
            missed: c.missed,
            not_covered: c.not_covered,
            unviable: c.unviable,
            errored: c.errored,
            timeout: c.timeout,
            builds: c.builds,
            cargo_invocations: 0,
            total: c.total(),
        }
    }
}

/// Keep edited and run mode summaries consistent, and omit empty details.
pub(crate) fn caught_details(timeouts: usize, crashes: usize) -> String {
    if timeouts == 0 && crashes == 0 {
        return String::new();
    }
    format!(" ({timeouts} by timeout, {crashes} by crash)")
}

pub fn print_outcomes(outcomes: &[Outcome], cargo_invocations: u64) {
    print_outcomes_for_language(outcomes, crate::lang::Language::Rust, cargo_invocations);
}

pub fn print_outcomes_for_language(
    outcomes: &[Outcome],
    language: crate::lang::Language,
    build_invocations: u64,
) {
    let tool = match language {
        crate::lang::Language::Go => "go",
        crate::lang::Language::Swift => "swift",
        crate::lang::Language::Rust => "cargo",
    };
    let c = OutcomeCounts::from_outcomes(outcomes);
    eprintln!(
        "outcomes: {} total — {} caught{}, {} missed, {} not covered, {} unviable, {} errored, {} timeout ({} mutant builds, {} {} invocations)",
        c.total(),
        c.caught,
        caught_details(c.caught_by_timeout, c.caught_by_crash),
        c.missed,
        c.not_covered,
        c.unviable,
        c.errored,
        c.timeout,
        c.builds,
        build_invocations,
        tool
    );
    for o in outcomes {
        match o.kind {
            VerdictKind::Missed => {
                eprintln!(
                    "  MISSED  {}  {}::{}  {}{}",
                    o.mutant.id,
                    o.mutant.package,
                    o.mutant.fqn,
                    o.mutant.replacement,
                    match o.message.as_deref() {
                        Some(crate::proptest::NOTE) => {
                            "  (proptest properties only; may vary between runs)".to_string()
                        }
                        Some(m) => format!("  ({m})"),
                        None => String::new(),
                    }
                );
            }
            VerdictKind::Timeout => {
                eprintln!(
                    "  TIMEOUT {}  {}  ({})",
                    o.mutant.id,
                    o.mutant.fqn,
                    o.test.as_deref().unwrap_or("?")
                );
            }
            VerdictKind::Errored => {
                eprintln!(
                    "  ERRORED {}  {}  ({})  {}",
                    o.mutant.id,
                    o.mutant.fqn,
                    o.test.as_deref().unwrap_or("?"),
                    o.message.as_deref().unwrap_or("")
                );
            }
            _ => {}
        }
    }
}

pub fn write_json(path: &Path, outcomes: &[Outcome], cargo_invocations: u64) -> Result<()> {
    write_json_with_profile(path, outcomes, cargo_invocations, &Default::default())
}

pub fn write_json_with_profile(
    path: &Path,
    outcomes: &[Outcome],
    cargo_invocations: u64,
    profile: &crate::cargo_profile::CargoProfile,
) -> Result<()> {
    write_json_with_metadata(path, outcomes, cargo_invocations, profile, None, None, None)
}

pub fn write_json_with_metadata(
    path: &Path,
    outcomes: &[Outcome],
    cargo_invocations: u64,
    profile: &crate::cargo_profile::CargoProfile,
    language: Option<crate::lang::Language>,
    go_provenance: Option<crate::lang::GoProvenance>,
    build_invocations: Option<u64>,
) -> Result<()> {
    let counts = OutcomeCounts::from_outcomes(outcomes);
    let target = if language == Some(crate::lang::Language::Go) {
        go_provenance
            .as_ref()
            .map(|p| format!("{}-{}", p.goos, p.goarch))
    } else if language == Some(crate::lang::Language::Swift) {
        None
    } else {
        crate::target::host_triple(Path::new(".")).ok()
    };
    let mut report = JsonReport {
        language,
        go_provenance,
        build_invocations,
        cargo_profile: profile.clone(),
        target,
        outcomes: outcomes.to_vec(),
        counts: CountReport::from(&counts),
    };
    report.counts.cargo_invocations = cargo_invocations;
    crate::util::write_atomic(path, serde_json::to_vec_pretty(&report)?)?;
    Ok(())
}

pub fn print_exhaustive(outcomes: &[Outcome]) {
    let c = OutcomeCounts::from_outcomes(outcomes);
    let denom = c.caught + c.missed;
    let score = if denom == 0 {
        1.0
    } else {
        c.caught as f64 / denom as f64
    };
    eprintln!(
        "mutation score: {:.1}%  ({}/{} caught; excluding not-covered/unviable/errored/timeout)",
        score * 100.0,
        c.caught,
        denom
    );

    let mut by_crate: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for o in outcomes {
        let e = by_crate.entry(o.mutant.package.clone()).or_default();
        match o.kind {
            VerdictKind::Caught => e.0 += 1,
            VerdictKind::Missed => e.1 += 1,
            _ => {}
        }
    }
    if !by_crate.is_empty() {
        eprintln!("per crate:");
        for (pkg, (caught, missed)) in &by_crate {
            let d = caught + missed;
            let s = if d == 0 {
                1.0
            } else {
                *caught as f64 / d as f64
            };
            eprintln!("  {pkg}: {:.1}%  ({caught}/{d})", s * 100.0);
        }
    }

    let mut missed_by_file: BTreeMap<String, Vec<&Outcome>> = BTreeMap::new();
    for o in outcomes {
        if o.kind == VerdictKind::Missed {
            missed_by_file
                .entry(o.mutant.path.clone())
                .or_default()
                .push(o);
        }
    }
    if missed_by_file.is_empty() {
        eprintln!("missed inventory: (none)");
        return;
    }
    eprintln!("missed inventory:");
    for (file, rows) in &missed_by_file {
        eprintln!("  {file}");
        for o in rows {
            eprintln!(
                "    {}  {}  {}",
                o.mutant.id, o.mutant.fqn, o.mutant.replacement
            );
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<crate::lang::Language>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_provenance: Option<crate::lang::GoProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_invocations: Option<u64>,
    pub sample_size: usize,
    pub agreements: usize,
    pub disagreements: Vec<AuditDisagreement>,
    /// Mutants the full suite caught but the selected tests did not: Missed
    /// or NotCovered with selection. Selection lost the test that kills them.
    pub lost_kills: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditDisagreement {
    pub mutant_id: String,
    pub fqn: String,
    pub package: String,
    pub selected: VerdictKind,
    pub full: VerdictKind,
}

pub fn audit_compare(selected: &[Outcome], full: &[Outcome]) -> AuditReport {
    let full_by: BTreeMap<&str, &Outcome> =
        full.iter().map(|o| (o.mutant.id.as_str(), o)).collect();
    let mut disagreements = Vec::new();
    let mut agreements = 0usize;
    let mut lost_kills = 0usize;
    for o in selected {
        let Some(other) = full_by.get(o.mutant.id.as_str()) else {
            disagreements.push(AuditDisagreement {
                mutant_id: o.mutant.id.clone(),
                fqn: o.mutant.fqn.clone(),
                package: o.mutant.package.clone(),
                selected: o.kind,
                full: o.kind,
            });
            continue;
        };
        // NotCovered with selection and Missed with the full suite say the
        // same thing: no test catches the mutant. The full suite only ran
        // tests that never reach it.
        if o.kind == other.kind
            || (o.kind == VerdictKind::NotCovered && other.kind == VerdictKind::Missed)
        {
            agreements += 1;
            continue;
        }
        if matches!(o.kind, VerdictKind::Missed | VerdictKind::NotCovered)
            && other.kind == VerdictKind::Caught
        {
            lost_kills += 1;
        }
        disagreements.push(AuditDisagreement {
            mutant_id: o.mutant.id.clone(),
            fqn: o.mutant.fqn.clone(),
            package: o.mutant.package.clone(),
            selected: o.kind,
            full: other.kind,
        });
    }
    AuditReport {
        language: None,
        go_provenance: None,
        build_invocations: None,
        sample_size: selected.len(),
        agreements,
        disagreements,
        lost_kills,
    }
}

pub fn print_audit(report: &AuditReport) {
    eprintln!("=== cargo-quicksilver audit-selection ===");
    eprintln!("sample: {}", report.sample_size);
    eprintln!("agreements: {}", report.agreements);
    eprintln!("disagreements: {}", report.disagreements.len());
    eprintln!(
        "kills lost by selection (full suite Caught, selected tests Missed or NotCovered): {}",
        report.lost_kills
    );
    for d in &report.disagreements {
        eprintln!(
            "  {}  {}  selected={:?} full={:?}",
            d.mutant_id, d.fqn, d.selected, d.full
        );
    }
}

pub fn print_list(mutants: &[crate::types::Mutant], mut out: impl Write) -> Result<()> {
    writeln!(out, "{} mutants", mutants.len())?;
    for m in mutants {
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            m.id, m.package, m.path, m.fqn, m.replacement
        )?;
    }
    Ok(())
}
