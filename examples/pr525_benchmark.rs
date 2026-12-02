//! Reproduce the PR #525 filter benchmark: cargo run --release --example pr525_benchmark.
//! Add -- --always to measure the corrected explicit grouping policy.
pub use laravel::{format, numeric};
#[path = "../crates/http/src/view/jinja/numbers.rs"]
mod numbers;

fn main() {
    use std::hint::black_box;
    use std::time::Instant;
    if std::env::args().any(|arg| arg == "--verify-review") {
        let mut env = minijinja::Environment::new();
        env.add_filter("number", numbers::number);
        env.add_filter("currency", numbers::currency);
        env.add_filter("percent", numbers::percent);
        for expression in [
            "[{{ none|number(locale='en') }}]",
            "[{{ none|currency('EUR', locale='en') }}]",
            "[{{ none|percent(locale='en') }}]",
            "{{ '1234.5'|number(2, locale='it', grouping='always') }}",
        ] {
            println!("{expression}: {:?}", env.render_str(expression, ()));
        }
        return;
    }
    let always = std::env::args().any(|arg| arg == "--always");
    let grouping = if always { ", grouping='always'" } else { "" };
    let rows: Vec<_> = (0..5000).map(|i| format!("{i}.50")).collect();
    println!("locale,scenario,round_ms,median_ms,net_ns_per_filter");
    for locale in [
        "ar_SA", "bg_BG", "cs_CZ", "de_DE", "el_GR", "en_GB", "en_US", "fr_FR", "hu_HU", "it_IT", "lv_LV", "nl_NL",
        "tr_TR",
    ] {
        let mut env = minijinja::Environment::new();
        env.add_filter("number", numbers::number);
        env.add_filter("currency", numbers::currency);
        env.add_filter("percent", numbers::percent);
        env.add_template("plain", "{% for r in rows %}{{ r }}{% endfor %}")
            .unwrap();
        let source = format!(
            "{{% for r in rows %}}{{{{ r|number(2, locale='{locale}'{grouping}) }}}}{{{{ r|currency('EUR', locale='{locale}'{grouping}) }}}}{{% endfor %}}"
        );
        env.add_template("filters", &source).unwrap();
        let context = minijinja::context!(rows => &rows);
        let mut control = 0.0;
        for scenario in ["plain", "filters"] {
            let template = env.get_template(scenario).unwrap();
            for _ in 0..2 {
                black_box(template.render(&context).unwrap());
            }
            let mut times = Vec::new();
            for _ in 0..7 {
                let start = Instant::now();
                black_box(template.render(&context).unwrap());
                times.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            let rounds = times.iter().map(|ms| format!("{ms:.6}")).collect::<Vec<_>>().join(";");
            times.sort_by(f64::total_cmp);
            let median = times[3];
            let net = if scenario == "plain" {
                control = median;
                0.0
            } else {
                (median - control) * 100.0
            };
            println!("{locale},{scenario},{rounds},{median:.6},{net:.3}");
        }
    }
}
