use router_core::{model::BrowserKind, smoke};
fn main() {
    std::panic::set_hook(Box::new(|_| eprintln!("Isolated browser check failed.")));
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 1 {
        eprintln!("Usage: router-smoke <Firefox|Zen|Chrome|Edge|Brave>");
        std::process::exit(2)
    };
    let Some(kind) = BrowserKind::ALL
        .into_iter()
        .find(|kind| kind.name() == args[0] && *kind != BrowserKind::Opera)
    else {
        eprintln!("Unsupported smoke-test browser.");
        std::process::exit(2)
    };
    let report = smoke::run(kind);
    match serde_json::to_string_pretty(&report) {
        Ok(value) => println!("{value}"),
        Err(_) => std::process::exit(1),
    };
    if !report.success() {
        std::process::exit(1)
    };
}
