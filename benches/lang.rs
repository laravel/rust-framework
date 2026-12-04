//! Times translation lookups and counts their allocations.
//!
//! ```text
//! cargo bench --bench lang
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use laravel::Application;
use laravel::config::Env;
use laravel::lang;

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator and only counts calls.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const ROUNDS: usize = 5;
const CALLS: usize = 200_000;

fn measure(name: &str, mut call: impl FnMut() -> String) {
    for _ in 0..1_000 {
        black_box(call());
    }
    let mut best = f64::MAX;
    let mut allocations = 0;
    for _ in 0..ROUNDS {
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        let started = Instant::now();
        for _ in 0..CALLS {
            black_box(call());
        }
        #[expect(clippy::cast_precision_loss, reason = "a few hundred thousand calls")]
        let nanos = started.elapsed().as_nanos() as f64 / CALLS as f64;
        best = best.min(nanos);
        allocations = (ALLOCATIONS.load(Ordering::Relaxed) - before) / CALLS;
    }
    println!("{name:<44} {best:>8.1} ns/call {allocations:>3} allocations/call");
}

fn main() {
    let root = tempfile::tempdir().expect("a temporary directory");
    std::fs::create_dir(root.path().join("lang")).expect("the lang directory");
    let mut french = serde_json::Map::new();
    let mut spanish = serde_json::Map::new();
    for line in 0..2_000 {
        french.insert(format!("Line {line}"), format!("Ligne {line}").into());
        spanish.insert(format!("Line {line}"), format!("Línea {line}").into());
    }
    french.insert("Welcome back, :name!".into(), "Bon retour, :name !".into());
    french.insert("Dashboard".into(), "Tableau de bord".into());
    french.insert("apple|apples".into(), "pomme|pommes".into());
    spanish.insert("Settings".into(), "Ajustes".into());
    for (file, lines) in [("fr.json", french), ("es.json", spanish)] {
        std::fs::write(
            root.path().join("lang").join(file),
            serde_json::to_vec(&lines).expect("JSON"),
        )
        .expect("a translation file");
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        Application::configure()
            .replace_env(Env::from_iter([
                ("APP_BASE_PATH", root.path().to_str().expect("a UTF-8 path")),
                ("APP_FALLBACK_LOCALE", "es"),
            ]))
            .create()
            .scope(async || {
                lang::set_locale("fr-CA");
                measure("get!, found in fr for fr-CA", || lang::get!("Dashboard"));
                measure("get!, one placeholder", || {
                    lang::get!("Welcome back, :name!", name = "Taylor")
                });
                measure("get!, :Name placeholder", || lang::get!("Hi :Name", name = "taylor"));
                measure("get!, found in the fallback (es)", || lang::get!("Settings"));
                measure("get!, translated nowhere", || lang::get!("Not translated"));
                measure("choice!, French rule", || lang::choice!("apple|apples", 0));
                measure("choice!, :count in a range", || {
                    lang::choice!("{0} None|[1,19] :count some|[20,*] :count many", 25)
                });
            })
            .await;
    });
}
