//! SwiftSyntax capture validation and file reconstruction.

use crate::capture::BodyRange;
use anyhow::Result;
use std::path::Path;

/// Match parsed Swift bodies and reconstruct the entire file to prove that no
/// bytes outside mapped bodies changed. Ambiguous overloads fail closed.
pub(crate) fn split_swift(
    original: &str,
    edited: &str,
    ranges: &[BodyRange],
    session: &Path,
    shadows: &crate::sitemap::SwiftShadows,
    ordinary: &[usize],
) -> Result<Vec<(u32, String)>> {
    use crate::lang::swift::syntax::scan_batch;
    use anyhow::{ensure, Context};
    let scans = scan_batch(session, &[original, edited], shadows, ordinary)?;
    let before = &scans[0];
    let after = &scans[1];
    let mut pairs = Vec::new();
    for range in ranges {
        let source = before
            .iter()
            .find(|f| {
                f.body_start_byte == range.start
                    && f.body_end_byte == range.end
                    && f.name == range.fqn
                    && f.dropped.is_none()
            })
            .with_context(|| {
                format!("map body for {} no longer matches Swift syntax", range.fqn)
            })?;
        let matches: Vec<_> = after.iter().filter(|f| f.name == source.name).collect();
        ensure!(
            matches.len() == 1,
            "Swift function {} is missing or ambiguous",
            range.fqn
        );
        let f = matches[0];
        if let Some(reason) = &f.dropped {
            anyhow::bail!(
                "Swift function {} is invalid or unsupported: {reason}",
                range.fqn
            );
        }
        let body = edited
            .get(f.body_start_byte..f.body_end_byte)
            .context("invalid Swift body range")?;
        ensure!(
            body.starts_with('{') && body.ends_with('}'),
            "invalid Swift body for {}",
            range.fqn
        );
        pairs.push((range, f.body_start_byte, f.body_end_byte));
    }
    pairs.sort_by_key(|(r, _, _)| r.start);
    let mut reconstructed = String::new();
    let mut old_pos = 0;
    let mut out = Vec::new();
    for (range, start, end) in pairs {
        ensure!(range.start >= old_pos, "overlapping Swift bodies");
        reconstructed.push_str(
            original
                .get(old_pos..range.start)
                .context("invalid map range")?,
        );
        let body = edited.get(start..end).context("invalid edited range")?;
        reconstructed.push_str(body);
        if original
            .get(range.start..range.end)
            .context("invalid map range")?
            != body
        {
            out.push((range.site_id, body.to_string()));
        }
        old_pos = range.end;
    }
    reconstructed.push_str(original.get(old_pos..).context("invalid map tail")?);
    ensure!(
        reconstructed == edited,
        "changes outside mapped function bodies or ambiguous function boundaries"
    );
    Ok(out)
}
