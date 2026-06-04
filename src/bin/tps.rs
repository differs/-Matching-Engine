use std::{
    env,
    hint::black_box,
    time::{Duration, Instant},
};

use matching_engine::{BookConfig, NoopSink, OrderBook, Price, Side};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Single,
    Ladder,
    Mixed,
}

impl Scenario {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "single" => Some(Self::Single),
            "ladder" => Some(Self::Ladder),
            "mixed" => Some(Self::Mixed),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct Args {
    scenario: Scenario,
    orders: usize,
    warmup_orders: usize,
    settle_ms: u64,
    depth: usize,
    min_price: Price,
    max_price: Price,
    max_orders: usize,
    pin_core: bool,
}

impl Args {
    fn parse() -> Self {
        Self::parse_from(env::args().skip(1))
    }

    fn parse_from<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut scenario = Scenario::Single;
        let mut orders = 1_000_000usize;
        let mut warmup_orders = 0usize;
        let mut settle_ms = 0u64;
        let mut depth = 0usize;
        let mut min_price = 1u32;
        let mut max_price = 100_000u32;
        let mut max_orders = 1_100_000usize;
        let mut pin_core = true;

        let mut args = args.into_iter().map(Into::into);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--scenario" => {
                    let value = args.next().expect("missing value for --scenario");
                    scenario =
                        Scenario::parse(&value).expect("scenario must be single|ladder|mixed");
                }
                "--orders" => {
                    orders = args
                        .next()
                        .expect("missing value for --orders")
                        .parse()
                        .expect("invalid --orders");
                }
                "--warmup-orders" => {
                    warmup_orders = args
                        .next()
                        .expect("missing value for --warmup-orders")
                        .parse()
                        .expect("invalid --warmup-orders");
                }
                "--settle-ms" => {
                    settle_ms = args
                        .next()
                        .expect("missing value for --settle-ms")
                        .parse()
                        .expect("invalid --settle-ms");
                }
                "--depth" => {
                    depth = args
                        .next()
                        .expect("missing value for --depth")
                        .parse()
                        .expect("invalid --depth");
                }
                "--min-price" => {
                    min_price = args
                        .next()
                        .expect("missing value for --min-price")
                        .parse()
                        .expect("invalid --min-price");
                }
                "--max-price" => {
                    max_price = args
                        .next()
                        .expect("missing value for --max-price")
                        .parse()
                        .expect("invalid --max-price");
                }
                "--max-orders" => {
                    max_orders = args
                        .next()
                        .expect("missing value for --max-orders")
                        .parse()
                        .expect("invalid --max-orders");
                }
                "--no-pin" => {
                    pin_core = false;
                }
                "--pin-core" => {
                    pin_core = true;
                }
                "--help" | "-h" => {
                    print_help_and_exit();
                }
                other => {
                    panic!("unknown argument: {other}");
                }
            }
        }

        if depth == 0 {
            depth = match scenario {
                Scenario::Single => orders
                    .saturating_add(warmup_orders)
                    .saturating_add(1024)
                    .max(8192),
                Scenario::Ladder => 8192,
                Scenario::Mixed => 8192,
            };
        }

        let seed_orders = match scenario {
            Scenario::Single => depth,
            Scenario::Ladder => depth.saturating_mul(8),
            Scenario::Mixed => (depth / 4).max(256).saturating_mul(8),
        };
        let required_capacity = seed_orders
            .saturating_add(warmup_orders)
            .saturating_add(orders)
            .saturating_add(1024);
        if max_orders < required_capacity {
            max_orders = required_capacity;
        }

        Self {
            scenario,
            orders,
            warmup_orders,
            settle_ms,
            depth,
            min_price,
            max_price,
            max_orders,
            pin_core,
        }
    }
}

#[derive(Clone, Copy)]
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    #[inline(always)]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    #[inline(always)]
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    #[inline(always)]
    fn range_u32(&mut self, lo: u32, hi: u32) -> u32 {
        debug_assert!(lo <= hi);
        lo + (self.next_u32() % (hi - lo + 1))
    }
}

fn print_help_and_exit() -> ! {
    eprintln!(
        "Usage: cargo run --release --bin tps -- [--scenario single|ladder|mixed] [--orders N] [--warmup-orders N] [--settle-ms N] [--depth N] [--min-price N] [--max-price N] [--max-orders N] [--no-pin]"
    );
    std::process::exit(0);
}

fn maybe_pin_to_core() {
    if let Some(core_id) = core_affinity::get_core_ids().and_then(|ids| ids.into_iter().next()) {
        let _ = core_affinity::set_for_current(core_id);
    }
}

fn seed_depth(book: &mut OrderBook, price: Price, depth: usize) {
    let mut sink = NoopSink;
    for _ in 0..depth {
        let result = book
            .place_limit(Side::Sell, price, 1, &mut sink)
            .expect("seeding must not fail");
        assert!(result.resting.is_some());
    }
}

fn seed_ladder(book: &mut OrderBook, mid: Price, depth: usize, min_price: Price, max_price: Price) {
    let mut sink = NoopSink;
    for offset in 1..=4u32 {
        let bid = mid.saturating_sub(offset).clamp(min_price, max_price);
        let ask = mid.saturating_add(offset).clamp(min_price, max_price);
        for _ in 0..depth {
            book.place_limit(Side::Buy, bid, 1, &mut sink)
                .expect("bid seed");
            book.place_limit(Side::Sell, ask, 1, &mut sink)
                .expect("ask seed");
        }
    }
}

fn run_single(book: &mut OrderBook, orders: usize, mid: Price) -> (u64, u64, usize) {
    let mut sink = NoopSink;
    let mut matched_units = 0u64;
    let mut trade_events = 0u64;

    for _ in 0..orders {
        let result = black_box(
            book.place_limit(Side::Buy, black_box(mid), black_box(1), &mut sink)
                .expect("match path"),
        );
        matched_units += result.filled_qty as u64;
        trade_events += result.traded_count as u64;
    }

    (matched_units, trade_events, book.resting_orders())
}

fn run_ladder(
    book: &mut OrderBook,
    orders: usize,
    mid: Price,
    min_price: Price,
    max_price: Price,
) -> (u64, u64, usize) {
    let mut sink = NoopSink;
    let mut matched_units = 0u64;
    let mut trade_events = 0u64;

    for i in 0..orders {
        let side = if i & 1 == 0 { Side::Buy } else { Side::Sell };
        let price = match side {
            Side::Buy => mid.saturating_add(4).clamp(min_price, max_price),
            Side::Sell => mid.saturating_sub(4).clamp(min_price, max_price),
        };
        let result = black_box(
            book.place_limit(side, black_box(price), black_box(1), &mut sink)
                .expect("ladder path"),
        );
        matched_units += result.filled_qty as u64;
        trade_events += result.traded_count as u64;
    }

    (matched_units, trade_events, book.resting_orders())
}

fn run_mixed(
    book: &mut OrderBook,
    orders: usize,
    mid: Price,
    min_price: Price,
    max_price: Price,
) -> (u64, u64, usize) {
    let mut sink = NoopSink;
    let mut rng = XorShift64::new(0x9e3779b97f4a7c15);
    let mut matched_units = 0u64;
    let mut trade_events = 0u64;

    for _ in 0..orders {
        let side = if rng.next_u32() & 1 == 0 {
            Side::Buy
        } else {
            Side::Sell
        };
        let aggressive = rng.next_u32() & 3 != 0;
        let offset = rng.range_u32(1, 4);
        let price = match (side, aggressive) {
            (Side::Buy, true) => mid.saturating_add(offset).clamp(min_price, max_price),
            (Side::Sell, true) => mid.saturating_sub(offset).clamp(min_price, max_price),
            (Side::Buy, false) => mid.saturating_sub(offset + 8).clamp(min_price, max_price),
            (Side::Sell, false) => mid.saturating_add(offset + 8).clamp(min_price, max_price),
        };
        let qty = 1 + (rng.next_u32() & 3);
        let result = black_box(
            book.place_limit(side, black_box(price), black_box(qty), &mut sink)
                .expect("mixed path"),
        );
        matched_units += result.filled_qty as u64;
        trade_events += result.traded_count as u64;
    }

    (matched_units, trade_events, book.resting_orders())
}

fn run_scenario(
    book: &mut OrderBook,
    scenario: Scenario,
    orders: usize,
    mid: Price,
    min_price: Price,
    max_price: Price,
) -> (u64, u64, usize) {
    match scenario {
        Scenario::Single => run_single(book, orders, mid),
        Scenario::Ladder => run_ladder(book, orders, mid, min_price, max_price),
        Scenario::Mixed => run_mixed(book, orders, mid, min_price, max_price),
    }
}

fn main() {
    let args = Args::parse();
    if args.pin_core {
        maybe_pin_to_core();
    }

    let cfg = BookConfig {
        min_price: args.min_price,
        max_price: args.max_price,
        max_orders: args.max_orders,
    };
    let mut book = OrderBook::new(cfg).expect("valid book config");
    let mid = args.min_price as u64 + ((args.max_price as u64 - args.min_price as u64) / 2);
    let mid = mid as u32;
    let seed_price = match args.scenario {
        Scenario::Single => mid,
        Scenario::Ladder => mid,
        Scenario::Mixed => mid,
    };

    match args.scenario {
        Scenario::Single => seed_depth(&mut book, seed_price, args.depth),
        Scenario::Ladder => seed_ladder(
            &mut book,
            seed_price,
            args.depth,
            args.min_price,
            args.max_price,
        ),
        Scenario::Mixed => {
            seed_ladder(
                &mut book,
                seed_price,
                (args.depth / 4).max(256),
                args.min_price,
                args.max_price,
            );
        }
    }

    if args.warmup_orders > 0 {
        // Warm the engine state before the timed measurement window.
        let _ = black_box(run_scenario(
            &mut book,
            args.scenario,
            args.warmup_orders,
            seed_price,
            args.min_price,
            args.max_price,
        ));
    }

    if args.settle_ms > 0 {
        std::thread::sleep(Duration::from_millis(args.settle_ms));
    }

    let start = Instant::now();
    let (matched_units, trade_events, resting) = run_scenario(
        &mut book,
        args.scenario,
        args.orders,
        seed_price,
        args.min_price,
        args.max_price,
    );
    let elapsed = start.elapsed();
    std::mem::forget(book);

    print_report(
        args.scenario,
        args.warmup_orders,
        args.settle_ms,
        args.orders,
        args.orders as u64,
        trade_events,
        matched_units,
        resting,
        elapsed,
    );
}

fn print_report(
    scenario: Scenario,
    warmup_orders: usize,
    settle_ms: u64,
    requested_orders: usize,
    processed_orders: u64,
    trade_events: u64,
    matched_units: u64,
    resting: usize,
    elapsed: Duration,
) {
    let secs = elapsed.as_secs_f64().max(f64::MIN_POSITIVE);
    let orders_per_sec = processed_orders as f64 / secs;
    let trade_events_per_sec = trade_events as f64 / secs;
    let matched_qty_per_sec = matched_units as f64 / secs;

    println!(
        "scenario={scenario:?} warmup_orders={warmup_orders} settle_ms={settle_ms} requested_orders={requested_orders} processed_orders={processed_orders} matched_units={matched_units} resting_orders={resting}"
    );
    println!(
        "elapsed_ms={:.3} orders_per_sec={:.2} trade_events_per_sec={:.2} matched_qty_per_sec={:.2}",
        elapsed.as_secs_f64() * 1_000.0,
        orders_per_sec,
        trade_events_per_sec,
        matched_qty_per_sec,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_warmup_orders_and_explicit_depth() {
        let args = Args::parse_from([
            "--scenario",
            "single",
            "--orders",
            "5000",
            "--warmup-orders",
            "4000",
            "--depth",
            "9001",
            "--min-price",
            "10",
            "--max-price",
            "20",
            "--max-orders",
            "12345",
            "--no-pin",
        ]);

        assert_eq!(args.scenario, Scenario::Single);
        assert_eq!(args.orders, 5000);
        assert_eq!(args.warmup_orders, 4000);
        assert_eq!(args.settle_ms, 0);
        assert_eq!(args.depth, 9001);
        assert_eq!(args.min_price, 10);
        assert_eq!(args.max_price, 20);
        assert_eq!(args.max_orders, 19025);
        assert!(!args.pin_core);
    }

    #[test]
    fn default_single_depth_accounts_for_warmup() {
        let args = Args::parse_from([
            "--scenario",
            "single",
            "--orders",
            "5000",
            "--warmup-orders",
            "4000",
            "--settle-ms",
            "250",
            "--no-pin",
        ]);

        assert_eq!(args.depth, 10_024);
        assert_eq!(args.max_orders, 1_100_000);
        assert_eq!(args.settle_ms, 250);
    }
}
