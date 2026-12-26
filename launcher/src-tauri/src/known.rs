//! The problems that are known already, and whether a session's log shows one. The list is `known-problems.json` of
//! the repository: the one this launcher was built with, or the one on the main branch now if that is newer. It is read
//! like any page; nothing of the player's goes there.

use std::{collections::BTreeMap, io::Read, time::Duration};

use anyhow::{Context, Result, ensure};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::updater;

const FORMAT: u64 = 1;
const BUILT_IN: &str = include_str!("../../../known-problems.json");
const FILE: &str = "known-problems.json";
/// Where the list is if a fork has none of its own.
const HOME: &str = "recompdev/tequila";
const MOST_BYTES: u64 = 4 << 20;
const PATIENCE: Duration = Duration::from_secs(6);

#[derive(Debug, Deserialize)]
pub struct List {
    format: u64,
    #[serde(default)]
    updated: String,
    #[serde(default)]
    problems: Vec<Problem>,
}

#[derive(Debug, Deserialize)]
struct Problem {
    id: String,
    title: String,
    player_title: Option<String>,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    issues: Vec<u64>,
    #[serde(default, rename = "match")]
    entries: Vec<Entry>,
    #[serde(default)]
    fixed: Fixed,
    workaround: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Fixed {
    official: Option<String>,
    marc: Option<String>,
    planned: Option<String>,
    #[serde(default)]
    partly: bool,
}

#[derive(Debug, Deserialize)]
struct Entry {
    strength: String,
    #[serde(default)]
    facts: BTreeMap<String, Value>,
    #[serde(default)]
    lines: Vec<String>,
    #[serde(default)]
    not_lines: Vec<String>,
    #[serde(default)]
    text: Vec<String>,
}

/// A known problem that a session shows.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub id: String,
    pub title: String,
    /// The log itself shows it. Otherwise it only resembles it, and something else may be behind it.
    pub proven: bool,
    /// Which session shows it, counted from 1, the newest.
    pub session: usize,
    /// It should have been fixed in the version that showed it.
    pub came_back: bool,
    /// This launcher has the fix; the session was one of an older version.
    pub fixed_here: bool,
    /// The released version to update to.
    pub fixed_in: Option<String>,
    /// The version the fix is meant for.
    pub planned: Option<String>,
    pub partly: bool,
    pub workaround: Option<String>,
    pub issues: Vec<u64>,
}

/// What is asked of the list.
pub struct Question<'a> {
    /// The newest first: what each log says, and its lines.
    pub sessions: &'a [(BTreeMap<&'static str, Value>, String)],
    /// What the player chose and wrote.
    pub category: &'a str,
    pub comment: &'a str,
    /// The version of this launcher.
    pub version: &'a str,
}

fn parse(text: &str) -> Result<List> {
    let list: List = serde_json::from_str(text).context("Reading the known problems")?;
    ensure!(list.format == FORMAT, "The list of known problems is of a later kind");
    Ok(list)
}

fn fetch(repo: &str) -> Option<List> {
    let client = reqwest::blocking::Client::builder().timeout(PATIENCE).redirect(reqwest::redirect::Policy::none()).build().ok()?;
    let answer = client.get(format!("https://raw.githubusercontent.com/{repo}/main/{FILE}")).send().ok()?.error_for_status().ok()?;
    let mut text = String::new();
    answer.take(MOST_BYTES).read_to_string(&mut text).ok()?;
    parse(&text).ok()
}

/// The list this launcher was built with.
pub fn built_in() -> List {
    parse(BUILT_IN).expect("the list this launcher was built with")
}

/// The newest list there is.
pub fn list() -> List {
    let own = built_in();
    let now = fetch(updater::REPO).or_else(|| (updater::REPO != HOME).then(|| fetch(HOME)).flatten());
    now.filter(|now| now.updated >= own.updated).unwrap_or(own)
}

/// Whether one line of `text` holds what `rule` looks for.
fn in_a_line(rule: &str, text: &str, any_case: bool) -> Option<bool> {
    let rule = RegexBuilder::new(rule).case_insensitive(any_case).multi_line(true).size_limit(4 << 20).build().ok()?;
    // (Mostly there is nothing at all, which one look at the whole tells. What goes over the end of a line is none.)
    Some(rule.is_match(text) && text.lines().any(|line| rule.is_match(line)))
}

fn holds(condition: &Value, fact: Option<&Value>) -> bool {
    let Some(fact) = fact.filter(|fact| !fact.is_null()) else { return false };
    let same = |want: &Value| match (want.as_f64(), fact.as_f64()) {
        (Some(want), Some(have)) => (want - have).abs() < 1e-6,
        _ => want == fact || fact.as_array().is_some_and(|list| list.contains(want)),
    };
    let Value::Object(rules) = condition else { return same(condition) };
    let order = |than: &Value| match (than, fact) {
        (Value::String(than), Value::String(have)) => updater::compare(have, than),
        _ => fact.as_f64()?.partial_cmp(&than.as_f64()?),
    };
    !rules.is_empty()
        && rules.iter().all(|(rule, with)| match rule.as_str() {
            "below" => order(with).is_some_and(|o| o.is_lt()),
            "at_least" => order(with).is_some_and(|o| o.is_ge()),
            "in" => with.as_array().is_some_and(|list| list.iter().any(&same)),
            "regex" => with.as_str().and_then(|rule| Regex::new(rule).ok()).is_some_and(|rule| match fact {
                Value::String(text) => rule.is_match(text),
                Value::Array(list) => list.iter().filter_map(Value::as_str).any(|text| rule.is_match(text)),
                _ => false,
            }),
            // (A condition of a later kind is not known to hold.)
            _ => false,
        })
}

impl Entry {
    fn matches(&self, facts: &BTreeMap<&'static str, Value>, log: &str, comment: &str) -> bool {
        if self.facts.is_empty() && self.lines.is_empty() && self.text.is_empty() {
            return false;
        }
        self.facts.iter().all(|(name, condition)| holds(condition, facts.get(name.as_str())))
            && self.text.iter().all(|rule| in_a_line(rule, comment, true) == Some(true))
            && self.lines.iter().all(|rule| in_a_line(rule, log, false) == Some(true))
            && self.not_lines.iter().all(|rule| in_a_line(rule, log, false) == Some(false))
    }
}

impl Fixed {
    /// The version with the fix that players of `version` get: a `-marc` build has a line of its own.
    fn for_line_of(&self, version: &str) -> Option<&str> {
        let own = self.marc.as_deref().filter(|_| is_marc(version));
        own.or(self.official.as_deref())
    }

    fn is_in(&self, version: &str) -> bool {
        let has = |fixed: &Option<String>| fixed.as_deref().and_then(|fixed| updater::compare(version, fixed)).is_some_and(|o| o.is_ge());
        has(&self.official) || (is_marc(version) && has(&self.marc))
    }
}

fn is_marc(version: &str) -> bool {
    version.contains("-marc")
}

impl List {
    /// Every known problem the sessions show, the surest first. Each counts once, for the newest session with it.
    pub fn find(&self, asked: &Question) -> Vec<Found> {
        let mut found: Vec<(bool, Found)> = self
            .problems
            .iter()
            .filter_map(|problem| {
                let of_this_kind = asked.category == "other" || problem.categories.is_empty() || problem.categories.iter().any(|c| c == asked.category);
                let here = problem.fixed.is_in(asked.version);
                let hit = |strength: &str| {
                    asked.sessions.iter().position(|(facts, log)| {
                        let ran = facts.get("version").and_then(Value::as_str);
                        // (What only resembles a problem that is fixed there is another one.)
                        (strength == "proven" || !ran.is_some_and(|ran| problem.fixed.is_in(ran)))
                            && problem.entries.iter().any(|entry| entry.strength == strength && entry.matches(facts, log, asked.comment))
                    })
                };
                // What the log proves is worth knowing whatever the player chose; a likeness only where they feel it.
                let (proven, session) = match hit("proven") {
                    Some(session) => (true, session),
                    None => (false, of_this_kind.then(|| hit("similar")).flatten()?),
                };
                let ran = asked.sessions[session].0.get("version").and_then(Value::as_str);
                let came_back = proven && !problem.fixed.partly && ran.is_some_and(|ran| problem.fixed.is_in(ran));
                Some((
                    of_this_kind,
                    Found {
                        id: problem.id.clone(),
                        title: problem.player_title.clone().unwrap_or_else(|| problem.title.clone()),
                        proven,
                        session: session + 1,
                        came_back,
                        fixed_here: here && !came_back,
                        fixed_in: (!here).then(|| problem.fixed.for_line_of(asked.version).map(str::to_owned)).flatten(),
                        planned: problem.fixed.planned.clone().filter(|planned| {
                            !here && problem.fixed.for_line_of(asked.version).is_none() && (is_marc(asked.version) || !is_marc(planned))
                        }),
                        partly: problem.fixed.partly,
                        workaround: problem.workaround.clone(),
                        issues: problem.issues.clone(),
                    },
                ))
            })
            .collect();
        found.sort_by_key(|(of_this_kind, found)| (!found.proven, !of_this_kind, found.session));
        found.into_iter().map(|(_, found)| found).collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn list(problem: Value) -> List {
        parse(&json!({"format": 1, "updated": "2026-01-01", "problems": [problem], "new": 1}).to_string()).unwrap()
    }

    fn problem(entry: Value, fixed: Value) -> List {
        list(json!({"id": "a", "title": "for us", "player_title": "for them", "categories": ["crash"], "issues": [5], "match": [entry], "fixed": fixed, "workaround": "do", "later": {}}))
    }

    fn ask(list: &List, facts: Value, log: &str, category: &str, comment: &str, version: &str) -> Vec<Found> {
        const NAMES: [&str; 9] = ["version", "gpu", "driver", "mods", "windows_build", "renderer", "vram_mib", "linux", "end"];
        let facts = NAMES.iter().filter_map(|name| Some((*name, facts.get(*name)?.clone()))).collect();
        list.find(&Question { sessions: &[(facts, log.into())], category, comment, version })
    }

    #[test]
    fn the_list_in_the_repository_is_one_this_launcher_reads() {
        let list = parse(BUILT_IN).unwrap();
        let mut ids: Vec<_> = list.problems.iter().map(|p| &p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), list.problems.len());
        for problem in &list.problems {
            assert!(!problem.entries.is_empty(), "{}", problem.id);
            for entry in &problem.entries {
                assert!(matches!(entry.strength.as_str(), "proven" | "similar"));
                assert!(entry.strength != "proven" || (!entry.lines.is_empty() && entry.text.is_empty()), "{}", problem.id);
                for rule in entry.lines.iter().chain(&entry.not_lines).chain(&entry.text) {
                    Regex::new(rule).unwrap();
                }
            }
        }
        assert!(parse(r#"{"format": 2, "problems": []}"#).is_err());
    }

    #[test]
    fn a_crash_at_a_known_address_is_proven_and_one_without_it_only_similar() {
        let list = parse(BUILT_IN).unwrap();
        let find = |log: &str, version: &str| ask(&list, json!({"version": version}), log, "crash", "", version);
        let found = find("[report] x\nlarp: unhandled exception 0x80000003 at tequila.exe+0x56abfa5 (x)\n", "0.7.1");
        assert_eq!((found.len(), found[0].id.as_str(), found[0].proven), (1, "rays-off-crash", true));
        assert!(found[0].workaround.is_some());
        let found = find("[stdout] engine native: not used: the game ended while starting: exit code: 0x80000003\n", "0.7.1");
        assert!(!found[0].proven);
        assert!(find("exception 0x80000003 at tequila.exe+0x56abfa51\n", "0.7.1").is_empty());
        assert!(find("all is well\n", "0.7.1").is_empty());
    }

    #[test]
    fn every_condition_of_one_entry_must_hold_and_an_unknown_fact_holds_nothing() {
        let entry = json!({"strength": "proven", "lines": ["one \\d", "two"], "not_lines": ["three"], "facts": {"gpu": {"regex": "RTX"}, "driver": {"below": 600.0, "at_least": 500}, "mods": "worldsmith", "windows_build": {"in": [19045, 26100]}, "version": {"at_least": "0.7.2-marc.4"}}});
        let list = problem(entry, json!({}));
        let good = json!({"gpu": "NVIDIA GeForce RTX 4060", "driver": 572.16, "mods": ["a", "worldsmith"], "windows_build": 26100, "version": "0.7.2-marc.10"});
        let found = |facts: &Value, log: &str| !ask(&list, facts.clone(), log, "crash", "", "0.7.1").is_empty();
        assert!(found(&good, "one 1\ntwo\n"));
        for log in ["one 1\n", "one 1\ntwo\nthree\n", "One 1\ntwo\n", "one\n1 two\n"] {
            assert!(!found(&good, log), "{log}");
        }
        for (key, value) in [("gpu", json!("AMD")), ("driver", json!(600.0)), ("driver", json!(499)), ("mods", json!([])), ("windows_build", json!(26200)), ("version", json!("0.7.2-marc.3")), ("gpu", Value::Null)] {
            let mut facts = good.clone();
            facts[key] = value;
            assert!(!found(&facts, "one 1\ntwo\n"), "{key}");
        }
        let mut facts = good.clone();
        facts.as_object_mut().unwrap().remove("driver");
        assert!(!found(&facts, "one 1\ntwo\n"));
    }

    #[test]
    fn a_likeness_is_told_only_for_what_the_player_chose_and_proof_always() {
        let similar = problem(json!({"strength": "similar", "text": ["black squares"]}), json!({}));
        assert_eq!(ask(&similar, json!({}), "", "crash", "Big\nBLACK Squares everywhere", "0.7.1").len(), 1);
        assert!(ask(&similar, json!({}), "", "sound", "black squares", "0.7.1").is_empty());
        assert_eq!(ask(&similar, json!({}), "", "other", "black squares", "0.7.1").len(), 1);
        let proven = problem(json!({"strength": "proven", "lines": ["x"]}), json!({}));
        assert_eq!(ask(&proven, json!({}), "x", "sound", "", "0.7.1").len(), 1);
        // An entry that asks nothing says nothing.
        assert!(ask(&problem(json!({"strength": "similar"}), json!({})), json!({}), "x", "crash", "", "0.7.1").is_empty());
    }

    #[test]
    fn which_version_has_the_fix_depends_on_the_line_the_player_is_on() {
        let entry = json!({"strength": "proven", "lines": ["x"]});
        let see = |fixed: Value, ran: &str, version: &str| ask(&problem(entry.clone(), fixed), json!({"version": ran}), "x", "crash", "", version).remove(0);
        let both = json!({"official": null, "marc": "0.7.2-marc.5", "planned": null});
        // An official 0.7.2 is later than marc.5, but does not have the fix by that.
        let found = see(both.clone(), "0.7.2", "0.7.2");
        assert!(!found.came_back && !found.fixed_here && found.fixed_in.is_none());
        let found = see(both.clone(), "0.7.2-marc.4", "0.7.2-marc.4");
        assert_eq!(found.fixed_in.as_deref(), Some("0.7.2-marc.5"));
        // Seen with an older version, and this one has the fix.
        let found = see(both.clone(), "0.7.2-marc.4", "0.7.2-marc.10");
        assert!(found.fixed_here && !found.came_back && found.fixed_in.is_none());
        assert!(see(both, "0.7.2-marc.10", "0.7.2-marc.10").came_back);
        let official = json!({"official": "0.7.3", "marc": null, "planned": null});
        assert_eq!(see(official.clone(), "0.7.2-marc.5", "0.7.2-marc.5").fixed_in.as_deref(), Some("0.7.3"));
        assert!(see(official, "0.7.3-marc.1", "0.8.0").fixed_here);
        let planned = json!({"official": null, "marc": null, "planned": "0.7.2-marc.5"});
        assert_eq!(see(planned.clone(), "0.7.2-marc.4", "0.7.2-marc.4").planned.as_deref(), Some("0.7.2-marc.5"));
        assert_eq!(see(planned, "0.7.1", "0.7.1").planned, None);
    }

    #[test]
    fn a_likeness_of_what_is_fixed_there_is_left_out() {
        let list = problem(json!({"strength": "similar", "lines": ["x"]}), json!({"official": "0.7.1"}));
        assert!(ask(&list, json!({"version": "0.7.1"}), "x", "crash", "", "0.7.1").is_empty());
        assert!(ask(&list, json!({"version": "0.7.0"}), "x", "crash", "", "0.7.1")[0].fixed_here);
    }
}
