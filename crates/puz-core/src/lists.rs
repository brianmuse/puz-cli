//! Word lists kept apart, and the merged view the fill uses.
//!
//! Each list keeps its own words and its own scores. Scores mean different things on different
//! lists (a 50 on one is not a 50 on another), so each list first maps its scores onto one common
//! scale with a few rules. The common scale is Spread the Wordlist's, the scale the rest of the
//! engine of swords-fill reads: 0 to 60, 50 is fine fill, 55 is the top of that list, under 50 is weak.
//!
//! The merged view has one entry per answer (letters a-z): the best rescored score among the
//! lists that have it. The user's own choices (`words`) come first: a liked word gets the top
//! score and a banned word never goes in, whatever the lists say (`merged_score`).
//!
//! Rescoring each list by rules onto one scale, then merging, is the idea of Grawlix by John
//! Kugelman (https://github.com/jkugelman/grawlix, MIT). No Grawlix code is used here. Its rule
//! tables were the starting point for the presets below, set against Spread the Wordlist's scores
//! for the words both lists have.
//!
//! No disk access: the host reads the files and passes the text in.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The highest score on the common scale (liked words get it).
pub const MAX_SCORE: u16 = 60;

/// One rescoring rule: a raw score range and a length range map to a score on the common scale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub raw: (u16, u16),
    /// Letters in the answer. (0, u16::MAX) is any length.
    pub len: (u16, u16),
    pub out: u16,
}

/// Named rule sets. `same`: the scores are already on the common scale.
///
/// `nediger` (scores 25 only if needed, 49 racy, 51 fine, 99 an asset): for the words both lists
/// have, Spread the Wordlist scores almost every Nediger 99 at 55, but scores a third or more of
/// the Nediger 51s under 50 (over half of those with 4 to 6 letters). So a 99 is 55, a 51 is 50
/// from 7 letters and 45 (weak) under that, a 25 is 40 and a racy word is 10 (kept out of fill
/// unless you like it). Short entries (1-2 letters) follow Grawlix's short-fill rule.
///
/// `grawlix` (a list already on Grawlix's scale of 0, 10, ... 60, such as its merged export): for
/// the words both lists have, Spread the Wordlist scores most Grawlix 50s and 60s at 50 or 55, most
/// 30s at 40 to 45, most 20s at 30 to 35, and most 0s at 10 to 20.
///
/// `wide` (a list scored 0 to 100 where 50 is fine, the scale many crossword apps use): 80 and up
/// is 55, 50 to 79 is 50, 40 to 49 is 45 (weak), and lower scores step down from there.
pub const PRESETS: &[(&str, &str)] = &[
    ("same", ""),
    ("nediger", "99@1-2=45,51@1-2=40,25@1-2=30,99=55,51@7+=50,51=45,25=40,49=10"),
    ("grawlix", "60=55,50=50,40=45,30=40,20=30,10=10,0=15"),
    ("wide", "80-100=55,50-79=50,40-49=45,30-39=40,20-29=30,0-19=10"),
];

/// The credit for the idea, shown wherever lists are listed.
pub const GRAWLIX_CREDIT: &str = "Rescoring lists onto one scale and merging them is an idea from Grawlix by John Kugelman (github.com/jkugelman/grawlix, MIT).";

/// A scale as stored: a preset's own name for a preset (any case; `0-60` is `same` and `0-100` is
/// `wide`), else the rules as written.
pub fn canonical_scale(scale: &str) -> String {
    let s = scale.trim();
    let s = match s {
        "0-60" => "same",
        "0-100" => "wide",
        _ => s,
    };
    match PRESETS.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)) {
        Some((n, _)) => n.to_string(),
        None => s.to_string(),
    }
}

/// The rules for a scale: a preset name (or `0-60`, `0-100`) or a rule string (`parse_rules`).
pub fn rules_for(scale: &str) -> Result<Vec<Rule>> {
    let s = canonical_scale(scale);
    let s = s.as_str();
    match PRESETS.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)) {
        Some((_, rules)) => parse_rules(rules),
        None => parse_rules(s),
    }
}

/// Rules written as `RAW[-RAW][@LEN[-LEN|+]]=OUT`, comma-separated, first match wins: for example
/// `99=55,51@7+=50,51=45`. A score no rule matches stays as it is (at most `MAX_SCORE`). Empty: no rules.
pub fn parse_rules(s: &str) -> Result<Vec<Rule>> {
    let range = |t: &str, what: &str| -> Result<(u16, u16)> {
        let t = t.trim();
        let num = |x: &str| x.trim().parse::<u16>().with_context(|| format!("{what} {x:?} is not a number"));
        Ok(if let Some(a) = t.strip_suffix('+') {
            (num(a)?, u16::MAX)
        } else if let Some((a, b)) = t.split_once('-') {
            (num(a)?, num(b)?)
        } else {
            let n = num(t)?;
            (n, n)
        })
    };
    let mut out = vec![];
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((cond, score)) = part.split_once('=') else { bail!("rule {part:?}: write RAW=SCORE, like 51=50") };
        let (raw, len) = match cond.split_once('@') {
            Some((r, l)) => (range(r, "score")?, range(l, "length")?),
            None => (range(cond, "score")?, (0, u16::MAX)),
        };
        let out_score: u16 = score.trim().parse().with_context(|| format!("rule {part:?}: {score:?} is not a score"))?;
        if out_score > MAX_SCORE {
            bail!("rule {part:?}: scores on the common scale go up to {MAX_SCORE}");
        }
        out.push(Rule { raw, len, out: out_score });
    }
    Ok(out)
}

/// A raw score on the common scale.
pub fn rescore(rules: &[Rule], raw: u16, len: usize) -> u16 {
    let len = len.min(u16::MAX as usize) as u16;
    rules
        .iter()
        .find(|r| (r.raw.0..=r.raw.1).contains(&raw) && (r.len.0..=r.len.1).contains(&len))
        .map(|r| r.out)
        .unwrap_or(raw.min(MAX_SCORE))
}

/// One entry of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Letters only, lower case.
    pub norm: Box<str>,
    pub raw: u16,
    /// The entry as the list writes it ("I can't tell you"), when that is more than its letters.
    pub written: Option<Box<str>>,
    /// The list's note on the entry (a third field: `entry;score;note`).
    pub note: Option<Box<str>>,
}

/// Split a line into entry, score and note: `entry;score` or `entry;score;note`. The score is the
/// first field after a `;` that is a number, so an entry may hold a `;` itself.
fn split_semi(line: &str) -> Option<(&str, u16, Option<&str>)> {
    for (i, _) in line.match_indices(';') {
        let rest = &line[i + 1..];
        let (num, note) = match rest.split_once(';') {
            Some((n, t)) => (n, Some(t.trim()).filter(|t| !t.is_empty())),
            None => (rest, None),
        };
        if let Ok(n) = num.trim().parse::<u16>() {
            return Some((line[..i].trim(), n, note));
        }
    }
    None
}

/// `entry<TAB>score[<TAB>note]` or `entry,score[,note]`: the first field after `sep` that is a number.
fn split_on(line: &str, sep: char) -> Option<(&str, u16, Option<&str>)> {
    let mut parts = line.splitn(3, sep);
    let word = parts.next()?;
    let n = parts.next()?.trim().parse::<u16>().ok()?;
    Some((word.trim(), n, parts.next().map(str::trim).filter(|t| !t.is_empty())))
}

/// One line as entry, score and note. `;` first (the usual form), then a tab, then a comma; a line
/// with no score is a plain entry at 50 (fine), so "Hello, Dolly" stays one entry. None: a `;`
/// with no score after it.
fn split_line(line: &str) -> Option<(&str, Option<u16>, Option<&str>)> {
    if line.contains(';') {
        return split_semi(line).map(|(w, n, t)| (w, Some(n), t));
    }
    for sep in ['\t', ','] {
        if let Some((w, n, t)) = split_on(line, sep) {
            return Some((w, Some(n), t));
        }
    }
    Some((line, None, None))
}

/// The score a line with no score gets: 50, fine fill.
pub const PLAIN_SCORE: u16 = 50;

/// A parsed list: entries sorted by `norm`, one per answer.
#[derive(Debug, Default)]
pub struct Parsed {
    pub entries: Vec<Entry>,
    /// Lines left out: no letters, a digit or a letter outside a-z, or a separator with no score.
    pub skipped: usize,
    /// The first line left out: its line number (from 1) and text.
    pub first_skipped: Option<(usize, String)>,
    /// Entries that had a score (the rest are plain lines at `PLAIN_SCORE`).
    pub scored: usize,
    /// Entries with a note.
    pub notes: usize,
    /// How many entries have each raw score (scored lines only).
    pub scores: std::collections::BTreeMap<u16, usize>,
    /// Comment lines (`#`) at the top, for telling known lists apart.
    pub header: String,
}

impl Parsed {
    pub fn get(&self, norm: &str) -> Option<&Entry> {
        self.entries.binary_search_by(|e| (*e.norm).cmp(norm)).ok().map(|i| &self.entries[i])
    }
}

/// Parse a list: `entry;score` or `entry;score;note` per line. A tab or a comma may stand for the
/// `;`, and a line with no score counts as 50. Spaces, hyphens and apostrophes may be in the
/// entry; the answer is its letters. When an answer is on two lines, the first line counts.
pub fn parse(text: &str) -> Parsed {
    let mut seen: HashMap<Box<str>, ()> = HashMap::new();
    let mut p = Parsed::default();
    let mut top = true;
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            if top && p.header.len() < 4096 {
                p.header += line;
                p.header.push('\n');
            }
            continue;
        }
        top = false;
        let skip = |p: &mut Parsed| {
            p.skipped += 1;
            if p.first_skipped.is_none() {
                p.first_skipped = Some((i + 1, line.chars().take(80).collect()));
            }
        };
        let Some((word, raw, note)) = split_line(line) else {
            skip(&mut p);
            continue;
        };
        if word.chars().any(|c| c.is_numeric() || (c.is_alphabetic() && !c.is_ascii_alphabetic())) {
            skip(&mut p);
            continue;
        }
        let norm: String = word.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_lowercase()).collect();
        if norm.is_empty() {
            skip(&mut p);
            continue;
        }
        let norm: Box<str> = norm.into();
        if seen.insert(norm.clone(), ()).is_some() {
            continue;
        }
        if let Some(n) = raw {
            p.scored += 1;
            *p.scores.entry(n).or_default() += 1;
        }
        if note.is_some() {
            p.notes += 1;
        }
        let written = (!word.eq_ignore_ascii_case(&norm)).then(|| Box::<str>::from(word));
        p.entries.push(Entry { norm, raw: raw.unwrap_or(PLAIN_SCORE), written, note: note.map(Box::from) });
    }
    p.entries.sort_by(|a, b| a.norm.cmp(&b.norm));
    p
}

/// A scale worked out from a list's own scores, and why: Nediger's 25/49/51/99, Grawlix's 0, 10,
/// ... 60, 0 to 100, or scores already on the common scale. Lists with no scores count as 50 each.
pub fn guess_scale(p: &Parsed) -> (&'static str, &'static str) {
    if p.scored == 0 {
        return ("same", "it has no scores, so each answer counts as 50 (fine)");
    }
    let total = p.scored as f64;
    let share = |f: &dyn Fn(u16) -> bool| p.scores.iter().filter(|(s, _)| f(**s)).map(|(_, n)| *n).sum::<usize>() as f64 / total;
    let max = *p.scores.keys().next_back().unwrap_or(&0);
    if share(&|s| matches!(s, 25 | 49 | 51 | 99)) >= 0.98 && p.scores.contains_key(&99) && p.scores.contains_key(&51) {
        return ("nediger", "its scores are Nediger's (25, 49, 51 and 99)");
    }
    if max <= MAX_SCORE {
        if share(&|s| s % 10 == 0) >= 0.98 && p.scores.len() >= 4 {
            return ("grawlix", "its scores are Grawlix's (0, 10, ... 60)");
        }
        return ("same", "its scores already run from 0 to 60, like Spread the Wordlist's");
    }
    ("wide", "its scores run up to 100")
}

/// One list going into the merge.
pub struct ListIn<'a> {
    pub id: &'a str,
    pub list: &'a Parsed,
    pub rules: &'a [Rule],
}

/// The merged view as a word list for the engine: `answer;score` per line, answers in byte order,
/// each at the best rescored score among `lists`.
pub fn merge(lists: &[ListIn]) -> String {
    let mut all: Vec<(&str, u16)> = Vec::with_capacity(lists.iter().map(|l| l.list.entries.len()).sum());
    for l in lists {
        all.extend(l.list.entries.iter().map(|e| (&*e.norm, rescore(l.rules, e.raw, e.norm.len()))));
    }
    // Same answer: highest score first, so dedup keeps it.
    all.sort_unstable_by(|a, b| a.0.cmp(b.0).then(b.1.cmp(&a.1)));
    all.dedup_by(|b, a| a.0 == b.0);
    let mut out = String::with_capacity(all.iter().map(|(w, _)| w.len() + 4).sum());
    for (w, s) in all {
        out.push_str(w);
        out.push(';');
        out.push_str(&s.to_string());
        out.push('\n');
    }
    out
}

/// Where an answer comes from: one list that has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Source {
    pub list: String,
    /// The list's own score.
    pub raw: u16,
    /// On the common scale.
    pub score: u16,
    /// The entry as that list writes it, when that is more than its letters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
    /// That list's note on the entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The lists that have an answer (any case; letters only count), in the lists' order.
pub fn sources(lists: &[ListIn], answer: &str) -> Vec<Source> {
    let n: String = answer.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_lowercase()).collect();
    lists
        .iter()
        .filter_map(|l| {
            let e = l.list.get(&n)?;
            Some(Source {
                list: l.id.to_string(),
                raw: e.raw,
                score: rescore(l.rules, e.raw, n.len()),
                written: e.written.as_deref().map(str::to_string),
                note: e.note.as_deref().map(str::to_string),
            })
        })
        .collect()
}

/// The user's own choice for an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mine {
    Liked,
    Banned,
}

/// The merge rule: the user's choice wins (a liked word gets `MAX_SCORE`; a banned word is out:
/// None), then the best rescored score among the lists. None when no list has it either.
pub fn merged_score(mine: Option<Mine>, sources: &[Source]) -> Option<u16> {
    match mine {
        Some(Mine::Liked) => Some(MAX_SCORE),
        Some(Mine::Banned) => None,
        None => sources.iter().map(|s| s.score).max(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_parse_and_rescore() {
        let r = rules_for("nediger").unwrap();
        assert_eq!(rescore(&r, 99, 12), 55);
        assert_eq!(rescore(&r, 99, 2), 45);
        assert_eq!(rescore(&r, 51, 8), 50);
        assert_eq!(rescore(&r, 51, 7), 50);
        assert_eq!(rescore(&r, 51, 5), 45);
        assert_eq!(rescore(&r, 25, 5), 40);
        assert_eq!(rescore(&r, 49, 9), 10);
        // Unmatched: kept, at most the top of the scale.
        assert_eq!(rescore(&r, 70, 5), 60);
        assert_eq!(rescore(&rules_for("same").unwrap(), 45, 5), 45);
        assert_eq!(parse_rules("40-49@3-5=30").unwrap(), vec![Rule { raw: (40, 49), len: (3, 5), out: 30 }]);
        assert!(parse_rules("51=99").is_err());
        assert!(parse_rules("51").is_err());
        assert!(parse_rules("x=5").is_err());
    }

    #[test]
    fn parse_keeps_written_form_and_first_line() {
        let p = parse("\u{feff}I can't tell you;99\nesne;30\nESNE;50\ncafé;51\n3D printer;51\n;51\nno score\nbad;x\n");
        assert_eq!(p.entries.len(), 3);
        let e = p.get("icanttellyou").unwrap();
        assert_eq!((e.raw, e.written.as_deref()), (99, Some("I can't tell you")));
        assert_eq!(p.get("esne").unwrap().raw, 30);
        assert_eq!(p.get("esne").unwrap().written, None);
        assert_eq!(p.get("noscore").unwrap().raw, 50);
        assert_eq!(p.skipped, 4);
        // A note, and a `;` inside the entry.
        let p = parse("'03 Bonnie and Clyde;60;2002 single\nStop; drop;50\n");
        let e = p.get("bonnieandclyde");
        assert!(e.is_none(), "digits: left out");
        let e = p.get("stopdrop").unwrap();
        assert_eq!((e.raw, e.note.as_deref()), (50, None));
        let p = parse("Bonnie and Clyde;60;A 1967 film\n");
        assert_eq!(p.get("bonnieandclyde").unwrap().note.as_deref(), Some("A 1967 film"));
    }

    #[test]
    fn merge_takes_best_rescored_score() {
        let stwl = parse("etui;30\nera;50\nzebra;55\n");
        let ned = parse("etui;51\nera;25\nI can't tell you;99\nracy word;49\n");
        let same = rules_for("same").unwrap();
        let nr = rules_for("nediger").unwrap();
        let lists = [ListIn { id: "stwl", list: &stwl, rules: &same }, ListIn { id: "nediger", list: &ned, rules: &nr }];
        let m = merge(&lists);
        assert_eq!(m, "era;50\netui;45\nicanttellyou;55\nracyword;10\nzebra;55\n");
        // Sorted, strictly rising: the engine's fast lookup needs it.
        let words: Vec<&str> = m.lines().map(|l| l.split(';').next().unwrap()).collect();
        assert!(words.windows(2).all(|w| w[0] < w[1]));
        // Provenance.
        let s = sources(&lists, "ETUI");
        assert_eq!(s.iter().map(|x| (x.list.as_str(), x.raw, x.score)).collect::<Vec<_>>(), vec![("stwl", 30, 30), ("nediger", 51, 45)]);
        let s = sources(&lists, "i can't tell you");
        assert_eq!(s[0].written.as_deref(), Some("I can't tell you"));
        assert!(sources(&lists, "qqq").is_empty());
    }

    #[test]
    fn merge_rule_user_wins() {
        let src = |list: &str, raw, score| Source { list: list.into(), raw, score, written: None, note: None };
        let s = vec![src("a", 30, 30), src("b", 51, 45)];
        assert_eq!(merged_score(None, &s), Some(45));
        assert_eq!(merged_score(Some(Mine::Liked), &s), Some(MAX_SCORE));
        assert_eq!(merged_score(Some(Mine::Banned), &s), None);
        assert_eq!(merged_score(Some(Mine::Liked), &[]), Some(MAX_SCORE));
        assert_eq!(merged_score(None, &[]), None);
    }

    #[test]
    fn parse_takes_tabs_commas_and_plain_words() {
        let p = parse("# Nediger list v2\napple\t60\tA fruit\nbanana,40\nHello, Dolly\nplain\nbad;\n");
        assert_eq!(p.get("apple").map(|e| (e.raw, e.note.as_deref())), Some((60, Some("A fruit"))));
        assert_eq!(p.get("banana").unwrap().raw, 40);
        assert_eq!(p.get("hellodolly").unwrap().raw, PLAIN_SCORE);
        assert_eq!(p.get("plain").unwrap().raw, PLAIN_SCORE);
        assert_eq!((p.scored, p.notes, p.skipped), (2, 1, 1));
        assert_eq!(p.first_skipped, Some((6, "bad;".to_string())));
        assert!(p.header.contains("Nediger"));
    }

    #[test]
    fn guess_scale_by_scores() {
        let g = |t: &str| guess_scale(&parse(t)).0;
        assert_eq!(g("a;99\nb;51\nc;25\nd;49\n"), "nediger");
        assert_eq!(g("a;60\nb;50\nc;30\nd;0\n"), "grawlix");
        assert_eq!(g("a;55\nb;50\nc;35\nd;25\n"), "same");
        assert_eq!(g("a;100\nb;50\nc;20\n"), "wide");
        assert_eq!(g("a\nb\n"), "same");
        assert_eq!(canonical_scale("0-100"), "wide");
        assert_eq!(canonical_scale("Nediger"), "nediger");
        assert_eq!(rescore(&rules_for("0-100").unwrap(), 50, 5), 50);
        assert_eq!(rescore(&rules_for("wide").unwrap(), 90, 5), 55);
        assert_eq!(rescore(&rules_for("wide").unwrap(), 45, 5), 45);
    }
}
