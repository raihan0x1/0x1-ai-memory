#![deny(clippy::string_slice)]

use crate::db::{
    MemoryDb, MemoryMatchRow, is_stale_skip_status, list_memory_texts_for_matching_locked,
    mark_memory_stale_locked, set_profile_locked,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const PROFILE_SETTINGS_KEY: &str = "profile";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleRule {
    pub pattern: String,
    pub date: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleRuleMatch {
    pub rule_index: usize,
    pub pattern: String,
    pub date: String,
    pub reason: String,
    pub memory_id: String,
    pub status: String,
    pub title: String,
    pub would_skip: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ProfileApplyPlan {
    pub profile: Option<String>,
    pub matches: Vec<StaleRuleMatch>,
}

#[derive(Debug, Clone, Default)]
pub struct ProfileApplyReport {
    pub profile_written: bool,
    pub marked_stale: usize,
    pub skipped: usize,
    pub matches: Vec<StaleRuleMatch>,
}

fn sqlite_readonly_uri(db_path: &Path, immutable: bool) -> String {
    let resolved = std::fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let mut uri = String::with_capacity(raw.len() + 32);
    uri.push_str("file:");
    for ch in raw.chars() {
        match ch {
            '%' => uri.push_str("%25"),
            '?' => uri.push_str("%3F"),
            '#' => uri.push_str("%23"),
            '\\' => uri.push('/'),
            other => uri.push(other),
        }
    }
    if immutable {
        uri.push_str("?mode=ro&immutable=1");
    } else {
        uri.push_str("?mode=ro");
    }
    uri
}

/// Opens a SQLite database strictly read-only without creating files, changing permissions,
/// running migrations, or contacting any daemon.
pub fn open_sqlite_readonly(db_path: &Path) -> Result<Connection> {
    if !db_path.exists() {
        anyhow::bail!("SQLite database not found at {}", db_path.display());
    }
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let has_active_wal = std::fs::metadata(&wal_path)
        .map(|m| m.len() > 0)
        .unwrap_or(false);
    let uri = sqlite_readonly_uri(db_path, !has_active_wal);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(&uri, flags).with_context(|| {
        format!(
            "Failed to open SQLite DB read-only at {}",
            db_path.display()
        )
    })
}

fn table_exists(conn: &Connection, table_name: &str) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table_name],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

/// Reads the global profile block strictly read-only. Tolerates older DBs without `settings` or `'profile'`.
pub fn read_profile_readonly(db_path: &Path) -> Result<Option<String>> {
    let conn = open_sqlite_readonly(db_path)?;
    if !table_exists(&conn, "settings")? {
        return Ok(None);
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [PROFILE_SETTINGS_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

/// Parses stale rules in `<text match> | <date> | <reason>` format (one rule per line).
pub fn parse_stale_rules(raw: &str) -> Result<Vec<StaleRule>> {
    let mut rules = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(3, '|').map(str::trim);
        let pattern = parts.next().unwrap_or("");
        let date = parts.next().unwrap_or("");
        let reason = parts.next().unwrap_or("");
        if pattern.is_empty() || date.is_empty() || reason.is_empty() {
            anyhow::bail!(
                "Invalid stale rule at line {} (expected `<text match> | <date> | <reason>`): {}",
                idx + 1,
                trimmed
            );
        }
        rules.push(StaleRule {
            pattern: pattern.to_string(),
            date: date.to_string(),
            reason: reason.to_string(),
        });
    }
    Ok(rules)
}

fn memory_matches_pattern(title: &str, summary: &str, content: &str, needle_lower: &str) -> bool {
    title.to_lowercase().contains(needle_lower)
        || summary.to_lowercase().contains(needle_lower)
        || content.to_lowercase().contains(needle_lower)
}

fn match_rules_against_rows(rows: &[MemoryMatchRow], rules: &[StaleRule]) -> Vec<StaleRuleMatch> {
    let mut matches = Vec::new();
    for (rule_index, rule) in rules.iter().enumerate() {
        let needle = rule.pattern.to_lowercase();
        for row in rows {
            if memory_matches_pattern(&row.title, &row.summary, &row.content, &needle) {
                matches.push(StaleRuleMatch {
                    rule_index,
                    pattern: rule.pattern.clone(),
                    date: rule.date.clone(),
                    reason: rule.reason.clone(),
                    memory_id: row.id.clone(),
                    status: row.status.clone(),
                    title: row.title.clone(),
                    would_skip: is_stale_skip_status(&row.status),
                });
            }
        }
    }
    matches
}

/// Plans a profile + stale-rules apply strictly read-only (for dry-run preview).
pub fn plan_profile_apply_readonly(
    db_path: &Path,
    profile: Option<&str>,
    rules: &[StaleRule],
) -> Result<ProfileApplyPlan> {
    let conn = open_sqlite_readonly(db_path)?;
    let clean_profile = profile
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if rules.is_empty() || !table_exists(&conn, "memories")? {
        return Ok(ProfileApplyPlan {
            profile: clean_profile,
            matches: Vec::new(),
        });
    }
    let mut stmt = conn.prepare(
        "SELECT id, status, title, summary, content FROM memories ORDER BY updated_at DESC, id ASC",
    )?;
    let rows: Vec<MemoryMatchRow> = stmt
        .query_map([], |r| {
            Ok(MemoryMatchRow {
                id: r.get(0)?,
                status: r.get(1)?,
                title: r.get(2)?,
                summary: r.get(3)?,
                content: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let matches = match_rules_against_rows(&rows, rules);
    Ok(ProfileApplyPlan {
        profile: clean_profile,
        matches,
    })
}

fn find_ambiguous_rules(rules: &[StaleRule], matches: &[StaleRuleMatch]) -> Vec<(usize, usize)> {
    rules
        .iter()
        .enumerate()
        .filter_map(|(idx, _)| {
            let eligible = matches
                .iter()
                .filter(|m| m.rule_index == idx && !m.would_skip)
                .count();
            (eligible > 1).then_some((idx, eligible))
        })
        .collect()
}

fn ensure_no_ambiguous_rules(rules: &[StaleRule], matches: &[StaleRuleMatch]) -> Result<()> {
    let ambiguous = find_ambiguous_rules(rules, matches);
    if ambiguous.is_empty() {
        return Ok(());
    }
    let details: Vec<String> = ambiguous
        .into_iter()
        .map(|(idx, count)| {
            format!(
                "rule #{} \"{}\" matched {} eligible memories",
                idx + 1,
                rules[idx].pattern,
                count
            )
        })
        .collect();
    anyhow::bail!(
        "Refusing to apply: ambiguous stale rule(s) match more than one eligible memory ({}). Refine each pattern to match at most 1 eligible row.",
        details.join("; ")
    );
}

/// Applies the profile and stale rules atomically to an already-opened writable `MemoryDb`.
/// Refuses without writing anything if any stale rule matches more than one eligible memory.
pub fn apply_profile_and_stale_rules(
    db: &MemoryDb,
    profile: Option<&str>,
    rules: &[StaleRule],
) -> Result<ProfileApplyReport> {
    let clean_profile = profile.map(str::trim).filter(|s| !s.is_empty());
    db.with_transaction(|tx| {
        let mut report = ProfileApplyReport::default();
        let matches = if rules.is_empty() {
            Vec::new()
        } else {
            let rows = list_memory_texts_for_matching_locked(tx)?;
            let matches = match_rules_against_rows(&rows, rules);
            ensure_no_ambiguous_rules(rules, &matches)?;
            matches
        };

        if let Some(text) = clean_profile {
            set_profile_locked(tx, text)?;
            report.profile_written = true;
        }

        let mut marked_ids = HashSet::new();
        for m in &matches {
            if m.would_skip || !marked_ids.insert(m.memory_id.clone()) {
                report.skipped += 1;
                continue;
            }
            if mark_memory_stale_locked(tx, &m.memory_id, &m.date, &m.reason)? {
                report.marked_stale += 1;
            } else {
                report.skipped += 1;
            }
        }
        report.matches = matches;
        Ok(report)
    })
}

fn append_rule_matches(out: &mut String, rule: &StaleRule, matches: &[&StaleRuleMatch]) {
    let total = matches.len();
    let eligible = matches.iter().filter(|m| !m.would_skip).count();
    let skipped = total - eligible;
    out.push_str(&format!(
        "- Rule \"{}\": date={} | reason={} | matches={} (eligible={}, skipped={})\n",
        rule.pattern, rule.date, rule.reason, total, eligible, skipped
    ));
    if eligible > 1 {
        out.push_str(&format!(
            "    [REFUSE] Ambiguous rule: matches {} eligible memories (max 1 allowed; refine the pattern)\n",
            eligible
        ));
    }
    if matches.is_empty() {
        out.push_str("    (no matching memories)\n");
        return;
    }
    for m in matches {
        let action = if m.would_skip {
            "SKIP"
        } else {
            "WOULD MARK STALE"
        };
        out.push_str(&format!(
            "    [{action}] id={} status={} title={}\n",
            m.memory_id, m.status, m.title
        ));
    }
}

/// Formats a human-readable dry-run report showing the profile and every matched memory.
pub fn format_dry_run_report(plan: &ProfileApplyPlan, rules: &[StaleRule]) -> String {
    let mut out = String::from("[DRY-RUN] Profile & stale-rules preview (read-only)\n");
    if let Some(ref prof) = plan.profile {
        out.push_str("\nProfile to store (settings.key = 'profile'):\n");
        out.push_str(prof);
        out.push('\n');
    }
    let ambiguous = find_ambiguous_rules(rules, &plan.matches);
    if !rules.is_empty() {
        out.push_str("\nStale rule matches:\n");
        for (idx, rule) in rules.iter().enumerate() {
            let rule_matches: Vec<&StaleRuleMatch> = plan
                .matches
                .iter()
                .filter(|m| m.rule_index == idx)
                .collect();
            append_rule_matches(&mut out, rule, &rule_matches);
        }
    }
    if !ambiguous.is_empty() {
        out.push_str(&format!(
            "\nDry-run complete: nothing was written. REFUSED: {} stale rule(s) match more than one eligible memory; --apply will be refused until each rule matches at most 1 eligible row.\n",
            ambiguous.len()
        ));
    } else {
        out.push_str(
            "\nDry-run complete: nothing was written. Re-run with --apply to write changes.\n",
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stale_rules_and_rejects_malformed_lines() {
        let raw = "\n# comment\npresent weak options | 2026-12-27 | no longer in force\nOwner push to main | 2026-12-29 | replaced\n";
        let rules = parse_stale_rules(raw).unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].pattern, "present weak options");
        assert_eq!(rules[0].date, "2026-12-27");
        assert_eq!(rules[0].reason, "no longer in force");
        assert!(parse_stale_rules("missing fields | 2026-12-29").is_err());
    }
}
