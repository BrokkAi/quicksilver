//! Shared site identity, grouping, activation and verdict comparisons.
//! The payload is private to a language's renderer and never enters a map.

pub use crate::lang::go::schema::build_go_sites;
pub use crate::lang::rust::schema::*;

use crate::report::JsonReport;
use crate::types::{Mutant, Outcome, VerdictKind};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct SiteVariant<P = String> {
    pub index: u32,
    pub mutant_id: String,
    pub return_kind: String,
    pub payload: P,
}

#[derive(Debug, Clone)]
pub struct Site<P = String> {
    pub site_id: u32,
    pub salt: u32,
    pub package: String,
    pub path: String,
    pub fqn: String,
    pub body_start_byte: usize,
    pub body_end_byte: usize,
    pub fn_start_byte: usize,
    pub identity_variant: u32,
    pub variants: Vec<SiteVariant<P>>,
}

impl<P> Site<P> {
    pub fn seed(&self) -> String {
        site_seed(&self.package, &self.path, &self.fqn, self.body_start_byte)
    }
}

pub fn site_seed(package: &str, path: &str, fqn: &str, body_start: usize) -> String {
    format!("{package}\0{path}\0{fqn}\0{body_start}")
}

pub fn default_site_hash(seed: &str, salt: u32) -> u32 {
    let mut h = Sha256::new();
    h.update(seed.as_bytes());
    h.update(salt.to_le_bytes());
    let d = h.finalize();
    u32::from_le_bytes([d[0], d[1], d[2], d[3]])
}

/// Assign unique `u32` site ids. `u32::MAX` is reserved (runtime "no mutant").
/// Collisions re-salt rather than fire two sites at once.
pub fn assign_unique_u32<F>(seeds: &[String], mut hash: F) -> Result<Vec<(u32, u32)>>
where
    F: FnMut(&str, u32) -> u32,
{
    let mut used = HashSet::new();
    let mut out = Vec::with_capacity(seeds.len());
    for seed in seeds {
        let mut salt = 0u32;
        loop {
            let id = hash(seed, salt);
            if id != u32::MAX && used.insert(id) {
                out.push((id, salt));
                break;
            }
            salt = salt.checked_add(1).context("site-id salt overflow")?;
            if salt > 100_000 {
                bail!("could not resolve site-id collision for {seed}");
            }
        }
    }
    Ok(out)
}

/// Input order within a site fixes the variant numbers. Order the sites
/// themselves by the seed fields before resolving hash collisions.
pub(crate) fn group_sites<'a, P>(
    variants: impl IntoIterator<Item = (&'a Mutant, P)>,
) -> Result<Vec<Site<P>>> {
    let mut groups = BTreeMap::new();
    for (m, payload) in variants {
        let key = (&m.package, &m.path, &m.fqn, m.body_start_byte);
        let site = groups.entry(key).or_insert_with(|| Site {
            site_id: 0,
            salt: 0,
            package: m.package.clone(),
            path: m.path.clone(),
            fqn: m.fqn.clone(),
            body_start_byte: m.body_start_byte,
            body_end_byte: m.body_end_byte,
            fn_start_byte: m.start_byte,
            identity_variant: 0,
            variants: Vec::new(),
        });
        site.variants.push(SiteVariant {
            index: site.variants.len() as u32,
            mutant_id: m.id.clone(),
            return_kind: m.return_kind.clone(),
            payload,
        });
        site.identity_variant = site.variants.len() as u32;
    }
    let mut stubs: Vec<_> = groups.into_values().collect();
    let seeds: Vec<String> = stubs.iter().map(|s| s.seed()).collect();
    let ids = assign_unique_u32(&seeds, default_site_hash)?;
    for (site, (id, salt)) in stubs.iter_mut().zip(ids) {
        site.site_id = id;
        site.salt = salt;
    }
    Ok(stubs)
}

pub fn chunk_sites<P: Clone>(sites: Vec<Site<P>>, batch_size: usize) -> Vec<Vec<Site<P>>> {
    if batch_size == 0 || sites.len() <= batch_size {
        return if sites.is_empty() {
            Vec::new()
        } else {
            vec![sites]
        };
    }
    sites.chunks(batch_size).map(|c| c.to_vec()).collect()
}

pub fn qs_mutant_env(site_id: u32, variant: u32) -> (String, String) {
    qs_mutants_env(&[(site_id, variant)])
}

/// Render one or more active schema variants. Entries are sorted by site id
/// so pair identities and environment values are reproducible.
pub fn qs_mutants_env(activations: &[(u32, u32)]) -> (String, String) {
    let mut activations = activations.to_vec();
    activations.sort_unstable();
    activations.dedup_by_key(|entry| entry.0);
    let value = activations
        .iter()
        .map(|(site, variant)| format!("{site}:{variant}"))
        .collect::<Vec<_>>()
        .join(";");
    ("QS_MUTANT".into(), value)
}

pub fn lookup_variant<'a, P>(sites: &'a [Site<P>], mutant_id: &str) -> Option<(&'a Site<P>, u32)> {
    for s in sites {
        for v in &s.variants {
            if v.mutant_id == mutant_id {
                return Some((s, v.index));
            }
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct VerdictDiff {
    pub mutant_id: String,
    pub fqn: String,
    pub v1: VerdictKind,
    pub v2: Option<VerdictKind>,
}

pub fn diff_verdicts(v1: &[Outcome], v2: &[Outcome]) -> Vec<VerdictDiff> {
    let v2_by: HashMap<&str, &Outcome> = v2.iter().map(|o| (o.mutant.id.as_str(), o)).collect();
    let mut diffs = Vec::new();
    for o in v1 {
        match v2_by.get(o.mutant.id.as_str()) {
            Some(other) if other.kind == o.kind => {}
            Some(other) => diffs.push(VerdictDiff {
                mutant_id: o.mutant.id.clone(),
                fqn: o.mutant.fqn.clone(),
                v1: o.kind,
                v2: Some(other.kind),
            }),
            None => diffs.push(VerdictDiff {
                mutant_id: o.mutant.id.clone(),
                fqn: o.mutant.fqn.clone(),
                v1: o.kind,
                v2: None,
            }),
        }
    }
    diffs
}

pub fn gate_differential(path: &Path, v2: &[Outcome]) -> Result<Vec<VerdictDiff>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read v1 json {}", path.display()))?;
    let report: JsonReport = serde_json::from_str(&text).context("parse v1 json")?;
    Ok(diff_verdicts(&report.outcomes, v2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number_mutant(fqn: &str, body_start: usize, body_end: usize, repl: &str) -> Mutant {
        Mutant {
            id: format!("{fqn}:{repl}"),
            package: "p".into(),
            path: "src/lib.rs".into(),
            fqn: fqn.into(),
            start_byte: body_start.saturating_sub(20),
            end_byte: body_end,
            start_line: 1,
            end_line: 3,
            body_start_byte: body_start,
            body_end_byte: body_end,
            replacement: repl.into(),
            return_kind: "number".into(),
        }
    }

    #[test]
    fn site_identity_and_variant_order_are_independent_of_payload_type() {
        let a = number_mutant("p::a", 1, 3, "{ 1 }");
        let b = number_mutant("p::a", 1, 3, "{ 0 }");
        let (rust, _) = build_sites(&[a.clone(), b.clone()]).unwrap();
        let go = build_go_sites(&[
            crate::lang::go::discover::GoDiscoveredMutant {
                mutant: a,
                builtin_assignments: vec!["__qs_r0 = 1".into()],
            },
            crate::lang::go::discover::GoDiscoveredMutant {
                mutant: b,
                builtin_assignments: Vec::new(),
            },
        ])
        .unwrap();
        assert_eq!(go.len(), 1);
        assert_eq!(rust[0].site_id, go[0].site_id);
        assert_eq!(go[0].identity_variant, 2);
        assert_eq!(go[0].variants[0].payload, ["__qs_r0 = 1"]);
        assert!(go[0].variants[1].payload.is_empty());
        for (r, g) in rust[0].variants.iter().zip(&go[0].variants) {
            assert_eq!((&r.mutant_id, r.index), (&g.mutant_id, g.index));
        }
    }
    #[test]
    fn multi_site_environment_is_sorted_and_deduplicated() {
        assert_eq!(
            qs_mutants_env(&[(9, 2), (3, 1), (9, 7)]),
            ("QS_MUTANT".into(), "3:1;9:2".into())
        );
        assert_eq!(qs_mutant_env(3, 1).1, "3:1");
    }

    #[test]
    fn site_id_collision_is_detected_at_generation() {
        let hash = |seed: &str, salt: u32| -> u32 {
            if salt == 0 {
                1
            } else {
                seed.len() as u32 + salt * 1000
            }
        };
        let ids = assign_unique_u32(&["aa".into(), "bb".into()], hash).unwrap();
        assert_ne!(ids[0].0, ids[1].0);
        assert!(
            ids.iter().any(|(_, salt)| *salt > 0),
            "expected a re-salt, got {ids:?}"
        );
        assert!(ids.iter().all(|(id, _)| *id != u32::MAX));
    }

    #[test]
    fn diff_verdicts_flags_mismatch_and_missing() {
        let mut a = number_mutant("p::a", 0, 1, "{ 0 }");
        a.id = "id-a".into();
        let mut b = number_mutant("p::b", 0, 1, "{ 0 }");
        b.id = "id-b".into();
        let v1 = vec![
            Outcome::caught(a.clone(), "t".into()),
            Outcome::missed(b.clone()),
        ];
        let v2 = vec![Outcome::caught(a, "t".into())];
        let diffs = diff_verdicts(&v1, &v2);
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].mutant_id, "id-b");
        assert_eq!(diffs[0].v2, None);
    }
}
