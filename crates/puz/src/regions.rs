//! `puz regions`: the room map. It splits the grid into regions that meet at only a few answers,
//! says how much room each one has, toughest first, and checks region by region whether the grid
//! can be filled (`swords_fill::region`).

use crate::fill::EngineArgs;
use crate::Ctx;
use anyhow::Result;
use swords_fill::{options, region, room_blocks};
use std::time::Duration;

/// Run `puz regions`.
pub fn run(ctx: &Ctx, puzzle: &str, why: bool, seconds: f64, no_check: bool, engine: &EngineArgs) -> Result<()> {
    let (p, _) = ctx.load(puzzle)?;
    let check = (!no_check).then(|| Duration::from_secs_f64(seconds.clamp(0.1, 600.0)));
    let r = region::regions(&p, &engine.options(), check, region::RELAX_TO)?;
    if engine.json {
        println!("{}", serde_json::to_string_pretty(&r)?);
    } else {
        print!("{}", region::render(&r, why, &format!("puz regions {puzzle}")));
        // No fill: name the black squares that add the most room (room only, so it stays quick).
        if why && matches!(r.verdict.fillable, region::Fillable::No | region::Fillable::Unknown) {
            let bo = room_blocks::BlockOptions { verify: 0, ..Default::default() };
            let b = room_blocks::suggest_blocks(&p, &engine.options(), &bo)?;
            print!("{}", room_blocks::render_hint(&b, &format!("puz blocks {puzzle}")));
        }
    }
    Ok(())
}

/// Run `puz blocks`.
pub fn blocks(ctx: &Ctx, puzzle: &str, region: Option<String>, limit: usize, verify: usize, seconds: f64, engine: &EngineArgs) -> Result<()> {
    let (p, _) = ctx.load(puzzle)?;
    let bo = room_blocks::BlockOptions { region, limit: limit.max(1), verify, check: Duration::from_secs_f64(seconds.clamp(0.1, 600.0)), ..Default::default() };
    let r = room_blocks::suggest_blocks(&p, &engine.options(), &bo)?;
    if engine.json {
        println!("{}", serde_json::to_string_pretty(&r)?);
    } else {
        print!("{}", room_blocks::render(&r, &format!("puz block {puzzle}")));
    }
    Ok(())
}

fn limit_of(limit: &str) -> Result<usize> {
    if limit.trim().eq_ignore_ascii_case("all") {
        return Ok(0);
    }
    limit.trim().parse::<usize>().ok().filter(|&n| n > 0).ok_or_else(|| anyhow::anyhow!("--limit takes a number or \"all\""))
}

/// Run `puz options`.
#[allow(clippy::too_many_arguments)]
pub fn options(ctx: &Ctx, puzzle: &str, name: &str, limit: &str, sort: &str, budget: Option<usize>, check_rest: bool, seconds: f64, why: bool, engine: &EngineArgs) -> Result<()> {
    let (p, _) = ctx.load(puzzle)?;
    let ask = options::Ask { limit: limit_of(limit)?, sort: options::Sort::parse(sort)?, budget, check_rest: if check_rest { 5 } else { 0 }, rest_seconds: 3.0, seconds, why, ..Default::default() };
    let r = options::region_options(&p, &engine.options(), name, &ask)?;
    if engine.json {
        println!("{}", serde_json::to_string_pretty(&r)?);
    } else {
        print!("{}", options::render(&r, &format!("puz fill {puzzle} --region {}", r.region)));
    }
    Ok(())
}

/// Run `puz fill --region`.
#[allow(clippy::too_many_arguments)]
pub fn fill(ctx: &Ctx, puzzle: &str, name: &str, pick: usize, lock: bool, write: bool, budget: Option<usize>, seconds: f64, engine: &EngineArgs) -> Result<()> {
    let (p, file) = ctx.load(puzzle)?;
    let ask = options::Ask { limit: pick.max(1), budget, seconds, ..Default::default() };
    let (q, f) = options::fill_region(&p, &engine.options(), name, &ask, pick, lock)?;
    if engine.json {
        println!("{}", serde_json::to_string_pretty(&f)?);
    } else {
        let o = f.option.as_ref().expect("an option");
        let words = o.answers.iter().map(|w| if w.weak { format!("{}*", w.word) } else { w.word.clone() }).collect::<Vec<_>>().join(" ");
        println!("Region {}: option {} of {}: {words}", f.region, pick.max(1), f.of);
        println!("{} weak here, {} forced next door. * = weak.", o.weak, o.glue_weak);
        if !f.seams.is_empty() {
            println!("Also filled {} square(s) between regions.", f.seams.len());
        }
        println!("{}", q.grid.join("\n"));
    }
    if write {
        q.save(&file)?;
        eprintln!("Wrote region {} to {}{}", f.region, file.display(), if lock { " and locked it" } else { "" });
    } else if !engine.json {
        println!("Add --write to save it (or --lock to save and lock it).");
    }
    Ok(())
}

/// Run `puz fill --all-regions`.
pub fn fill_all(ctx: &Ctx, puzzle: &str, write: bool, budget: Option<usize>, seconds: f64, engine: &EngineArgs) -> Result<()> {
    let (mut p, file) = ctx.load(puzzle)?;
    let ask = options::Ask { budget, seconds, ..Default::default() };
    let r = options::fill_all(&p, &engine.options(), &ask)?;
    if engine.json {
        println!("{}", serde_json::to_string_pretty(&r)?);
    } else {
        for s in &r.steps {
            println!("Region {}: option {} of {}: {}", s.region, s.pick, s.of, s.words.join(" "));
        }
        println!("{}", r.message);
        if !r.weak.is_empty() {
            println!("Weak: {}", r.weak.iter().map(|w| format!("{} {}", w.label, w.word)).collect::<Vec<_>>().join(", "));
        }
        println!("{}", r.grid.join("\n"));
    }
    if write && matches!(r.status, swords_fill::engine::FillStatus::Filled) {
        puz_core::edit::set_grid(&mut p, r.grid.clone())?;
        p.save(&file)?;
        eprintln!("Wrote fill to {}", file.display());
    }
    Ok(())
}

/// Run `puz lock --region` and `puz clear --region`.
pub fn lock_or_clear(ctx: &Ctx, puzzle: &str, name: &str, clear: bool, remove: bool, json: bool) -> Result<()> {
    let (mut p, file) = ctx.load(puzzle)?;
    let msg = if clear {
        options::clear_region(&mut p, name)?.0
    } else {
        options::lock_region(&mut p, name, !remove)?.0
    };
    p.save(&file)?;
    if json {
        println!("{}", serde_json::json!({ "message": msg, "locked": p.locked }));
    } else {
        println!("{msg}");
    }
    Ok(())
}
