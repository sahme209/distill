//! Savings reports: `distill gain` (terminal) and `distill report` (HTML).

use crate::store::{self, Record};
use anyhow::Result;
use std::collections::BTreeMap;

#[derive(Default, Clone)]
struct Agg {
    commands: usize,
    distilled: usize,
    raw: usize,
    out: usize,
    overhead_us: u64,
}

impl Agg {
    fn add(&mut self, r: &Record) {
        self.commands += 1;
        if r.out_tokens < r.raw_tokens {
            self.distilled += 1;
        }
        self.raw += r.raw_tokens;
        self.out += r.out_tokens;
        self.overhead_us += r.overhead_us;
    }
    fn saved(&self) -> usize {
        self.raw.saturating_sub(self.out)
    }
    fn pct(&self) -> f64 {
        if self.raw == 0 {
            0.0
        } else {
            self.saved() as f64 * 100.0 / self.raw as f64
        }
    }
}

struct Summary {
    total: Agg,
    by_filter: Vec<(String, Agg)>,
    by_project: Vec<(String, Agg)>,
    by_day: Vec<(String, Agg)>,
    top: Vec<Record>,
}

fn summarize(recs: &[Record]) -> Summary {
    let mut total = Agg::default();
    let mut f: BTreeMap<String, Agg> = BTreeMap::new();
    let mut p: BTreeMap<String, Agg> = BTreeMap::new();
    let mut d: BTreeMap<String, Agg> = BTreeMap::new();
    for r in recs {
        total.add(r);
        f.entry(r.filter.clone()).or_default().add(r);
        p.entry(r.project.clone()).or_default().add(r);
        d.entry(day(r.ts)).or_default().add(r);
    }
    let sort = |m: BTreeMap<String, Agg>| {
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1.saved()));
        v
    };
    let mut top: Vec<Record> = recs.to_vec();
    top.sort_by_key(|r| std::cmp::Reverse(r.raw_tokens.saturating_sub(r.out_tokens)));
    top.truncate(10);
    Summary { total, by_filter: sort(f), by_project: sort(p), by_day: d.into_iter().collect(), top }
}

/// `YYYY-MM-DD` (UTC) from unix seconds, without a date library.
fn day(ts: u64) -> String {
    let days = (ts / 86_400) as i64;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dd = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, dd)
}

fn num(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn since(days: u64) -> u64 {
    if days == 0 {
        0
    } else {
        store::now().saturating_sub(days * 86_400)
    }
}

pub fn gain(days: u64) -> Result<()> {
    let recs = store::records(since(days))?;
    if recs.is_empty() {
        println!("No distilled commands yet. Install the hook with `distill init claude`, then use your agent as usual.");
        return Ok(());
    }
    let s = summarize(&recs);
    let t = &s.total;
    let window = if days == 0 { "all time".to_string() } else { format!("last {days} days") };
    println!("Distill savings ({window})");
    println!("  commands        {}  ({} distilled)", num(t.commands), num(t.distilled));
    println!("  tokens in       ~{}", num(t.raw));
    println!("  tokens out      ~{}", num(t.out));
    println!("  tokens saved    ~{}  ({:.1}%)", num(t.saved()), t.pct());
    println!("  avg overhead    {:.2} ms per command", t.overhead_us as f64 / 1000.0 / t.commands.max(1) as f64);
    println!();
    println!("  {:<16} {:>8} {:>12} {:>7}", "filter", "commands", "saved", "rate");
    for (name, a) in s.by_filter.iter().take(12) {
        println!("  {:<16} {:>8} {:>12} {:>6.1}%", name, a.commands, format!("~{}", num(a.saved())), a.pct());
    }
    if s.by_project.len() > 1 {
        println!();
        println!("  {:<24} {:>8} {:>12}", "project", "commands", "saved");
        for (name, a) in s.by_project.iter().take(8) {
            println!("  {:<24} {:>8} {:>12}", truncate(name, 24), a.commands, format!("~{}", num(a.saved())));
        }
    }
    println!();
    println!("HTML report: distill report -o distill-report.html");
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "…"
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Horizontal bar chart (one series, single hue) as inline SVG.
fn hbar_svg(rows: &[(String, Agg)]) -> String {
    let rows: Vec<_> = rows.iter().filter(|(_, a)| a.saved() > 0).take(12).collect();
    if rows.is_empty() {
        return "<p class=muted>No savings recorded yet.</p>".into();
    }
    let max = rows.iter().map(|(_, a)| a.saved()).max().unwrap_or(1).max(1) as f64;
    let (label_w, bar_w, row_h) = (130.0, 420.0, 30.0);
    let h = rows.len() as f64 * row_h + 8.0;
    let mut svg = format!(
        "<svg viewBox='0 0 {} {h}' role='img' aria-label='Tokens saved by filter'>",
        label_w + bar_w + 110.0
    );
    for (i, (name, a)) in rows.iter().enumerate() {
        let y = i as f64 * row_h + 4.0;
        let w = (a.saved() as f64 / max * bar_w).max(2.0);
        let tip = format!("{}: ~{} tokens saved from ~{} ({:.1}%), {} commands", name, num(a.saved()), num(a.raw), a.pct(), a.commands);
        svg.push_str(&format!(
            "<g class='hit' data-tip='{tip}'><rect x='0' y='{y}' width='{}' height='{row_h}' fill='transparent'/>\
             <text x='{}' y='{}' class='lbl' text-anchor='end'>{}</text>\
             <path class='bar' d='M{label_w},{} h{} a4,4 0 0 1 4,4 v{} a4,4 0 0 1 -4,4 h-{} z'/>\
             <text x='{}' y='{}' class='val'>~{}</text></g>",
            label_w + bar_w + 110.0,
            label_w - 10.0,
            y + 19.0,
            esc(name),
            y + 6.0,
            (w - 4.0).max(0.0),
            row_h - 20.0,
            (w - 4.0).max(0.0),
            label_w + w + 8.0,
            y + 19.0,
            num(a.saved()),
            tip = esc(&tip),
        ));
    }
    svg.push_str("</svg>");
    svg
}

/// Daily column chart of tokens saved (one series).
fn daily_svg(rows: &[(String, Agg)]) -> String {
    let rows: Vec<_> = rows.iter().rev().take(30).rev().collect();
    if rows.len() < 2 {
        return String::new();
    }
    let max = rows.iter().map(|(_, a)| a.saved()).max().unwrap_or(1).max(1) as f64;
    let (w, h, pad) = (660.0, 180.0, 24.0);
    let step = w / rows.len() as f64;
    let bw = (step - 2.0).clamp(2.0, 28.0);
    let mut svg = format!("<svg viewBox='0 0 {w} {}' role='img' aria-label='Tokens saved per day'>", h + pad);
    svg.push_str(&format!("<line x1='0' x2='{w}' y1='{h}' y2='{h}' class='axis'/>"));
    for (i, (d, a)) in rows.iter().enumerate() {
        let bh = (a.saved() as f64 / max * (h - 10.0)).max(if a.saved() > 0 { 2.0 } else { 0.0 });
        let x = i as f64 * step + (step - bw) / 2.0;
        let tip = format!("{d}: ~{} tokens saved, {} commands", num(a.saved()), a.commands);
        let r = 4.0_f64.min(bh / 2.0).min(bw / 2.0);
        svg.push_str(&format!(
            "<g class='hit' data-tip='{}'><rect x='{}' y='0' width='{step}' height='{h}' fill='transparent'/>\
             <path class='bar' d='M{x},{h} v-{} a{r},{r} 0 0 1 {r},-{r} h{} a{r},{r} 0 0 1 {r},{r} v{} z'/></g>",
            esc(&tip),
            i as f64 * step,
            (bh - r).max(0.0),
            (bw - 2.0 * r).max(0.0),
            (bh - r).max(0.0),
        ));
    }
    let first = &rows[0].0;
    let last = &rows[rows.len() - 1].0;
    svg.push_str(&format!(
        "<text x='0' y='{}' class='tick'>{first}</text><text x='{w}' y='{}' class='tick' text-anchor='end'>{last}</text></svg>",
        h + 18.0,
        h + 18.0
    ));
    svg
}

pub fn report(days: u64, out: &str) -> Result<()> {
    let recs = store::records(since(days))?;
    let s = summarize(&recs);
    let t = &s.total;
    let window = if days == 0 { "all time".to_string() } else { format!("last {days} days") };

    let mut table = String::new();
    for (name, a) in &s.by_filter {
        table.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>~{}</td><td>~{}</td><td>~{}</td><td>{:.1}%</td></tr>",
            esc(name), a.commands, num(a.raw), num(a.out), num(a.saved()), a.pct()
        ));
    }
    let mut top = String::new();
    for r in &s.top {
        top.push_str(&format!(
            "<tr><td><code>{}</code></td><td>{}</td><td>~{}</td><td>~{}</td><td>{}</td></tr>",
            esc(&r.cmd), esc(&r.filter), num(r.raw_tokens), num(r.out_tokens), r.exit
        ));
    }
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Distill savings report</title>
<style>
:root{{--surface:#fff;--text:#191919;--muted:#666;--line:#e5e5e5;--series:#257de0}}
@media (prefers-color-scheme:dark){{:root{{--surface:#191919;--text:#efefef;--muted:#9c9c9c;--line:#333;--series:#338ced}}}}
body{{margin:0;background:var(--surface);color:var(--text);font:15px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}}
main{{max-width:900px;margin:0 auto;padding:32px 20px}}
h1{{font-size:24px;margin:0 0 4px}} h2{{font-size:17px;margin:36px 0 8px}}
.muted{{color:var(--muted)}}
.tiles{{display:grid;grid-template-columns:repeat(auto-fit,minmax(180px,1fr));gap:12px;margin-top:20px}}
.tile{{border:1px solid var(--line);border-radius:10px;padding:14px 16px}}
.tile b{{display:block;font-size:26px;font-variant-numeric:tabular-nums}}
svg{{width:100%;height:auto;overflow:visible}}
.bar{{fill:var(--series)}} .hit:hover .bar{{opacity:.8}}
.lbl,.val,.tick{{fill:var(--muted);font-size:12px}} .lbl{{fill:var(--text)}}
.axis{{stroke:var(--line)}}
table{{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums;font-size:14px}}
th,td{{text-align:left;padding:6px 8px;border-bottom:1px solid var(--line)}} th{{color:var(--muted);font-weight:500}}
td:nth-child(n+2),th:nth-child(n+2){{text-align:right}}
code{{font-size:13px}}
#tip{{position:fixed;pointer-events:none;background:var(--text);color:var(--surface);padding:6px 9px;border-radius:6px;font-size:13px;display:none;max-width:320px}}
</style></head><body><main>
<h1>Distill savings report</h1>
<div class="muted">{window} · token counts are estimates</div>
<div class="tiles">
<div class="tile"><span class="muted">Tokens saved</span><b>~{saved}</b></div>
<div class="tile"><span class="muted">Reduction</span><b>{pct:.1}%</b></div>
<div class="tile"><span class="muted">Commands distilled</span><b>{distilled} / {commands}</b></div>
<div class="tile"><span class="muted">Avg overhead</span><b>{overhead:.2} ms</b></div>
</div>
<h2>Tokens saved by filter</h2>
{bars}
<h2>Tokens saved per day</h2>
{daily}
<h2>By filter</h2>
<table><tr><th>Filter</th><th>Commands</th><th>Tokens in</th><th>Tokens out</th><th>Saved</th><th>Rate</th></tr>{table}</table>
<h2>Biggest wins</h2>
<table><tr><th>Command</th><th>Filter</th><th>In</th><th>Out</th><th>Exit</th></tr>{top}</table>
</main><div id="tip"></div>
<script>
const tip=document.getElementById('tip');
document.querySelectorAll('.hit').forEach(g=>{{
 g.addEventListener('mousemove',e=>{{tip.textContent=g.dataset.tip;tip.style.display='block';tip.style.left=(e.clientX+12)+'px';tip.style.top=(e.clientY+12)+'px'}});
 g.addEventListener('mouseleave',()=>tip.style.display='none');
}});
</script></body></html>"#,
        saved = num(t.saved()),
        pct = t.pct(),
        distilled = num(t.distilled),
        commands = num(t.commands),
        overhead = t.overhead_us as f64 / 1000.0 / t.commands.max(1) as f64,
        bars = hbar_svg(&s.by_filter),
        daily = { let d = daily_svg(&s.by_day); if d.is_empty() { "<p class=muted>Needs at least two days of data.</p>".to_string() } else { d } },
    );
    std::fs::write(out, html)?;
    println!("Wrote {out}");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn day_formatting() {
        assert_eq!(super::day(0), "1970-01-01");
        assert_eq!(super::day(1_764_720_000), "2025-12-03");
        assert_eq!(super::num(1234567), "1,234,567");
    }
}
