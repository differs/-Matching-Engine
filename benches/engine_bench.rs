use std::{env, hint::black_box, process, time::Duration};

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput};
use matching_engine::{
    BookConfig, MappedOrderBook, NoopSink, OrderBook, OrderHandle, Price, Qty, Side,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchSelection {
    All,
    MatchHot,
    PartialFill,
    CancelStorm,
    ReplaceFlow,
    ReplaceFlip,
}

impl BenchSelection {
    fn parse(value: &str) -> Self {
        let normalized = value.replace('-', "_");
        match normalized.as_str() {
            "all" => Self::All,
            "match_hot" => Self::MatchHot,
            "partial_fill" => Self::PartialFill,
            "cancel_storm" => Self::CancelStorm,
            "replace_flow" => Self::ReplaceFlow,
            "replace_flip" => Self::ReplaceFlip,
            _ => {
                eprintln!(
                    "invalid --only value: {value} (expected one of: all, match_hot, partial_fill, cancel_storm, replace_flow, replace_flip)"
                );
                process::exit(2);
            }
        }
    }

    #[inline(always)]
    fn matches(self, target: BenchSelection) -> bool {
        matches!(self, Self::All) || self == target
    }
}

#[derive(Clone, Copy, Debug)]
struct BenchConfig {
    ops: usize,
    min_price: Price,
    max_price: Price,
    qty: Qty,
    pin_core: bool,
    only: BenchSelection,
}

impl BenchConfig {
    fn parse() -> Self {
        let mut ops = 2_000usize;
        let mut min_price = 90u32;
        let mut max_price = 110u32;
        let mut qty = 1u32;
        let mut pin_core = true;
        let mut only = BenchSelection::All;

        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--ops" => {
                    ops = args
                        .next()
                        .expect("missing value for --ops")
                        .parse()
                        .expect("invalid --ops");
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
                "--qty" => {
                    qty = args
                        .next()
                        .expect("missing value for --qty")
                        .parse()
                        .expect("invalid --qty");
                }
                "--only" => {
                    only = BenchSelection::parse(
                        args.next().expect("missing value for --only").as_str(),
                    );
                }
                "--no-pin" => {
                    pin_core = false;
                }
                "--pin-core" => {
                    pin_core = true;
                }
                "--help" | "-h" => {
                    Self::print_help_and_exit();
                }
                _ => {
                    // Ignore unknown args so Criterion-style flags do not break the workload runner.
                }
            }
        }

        if ops == 0 {
            eprintln!("--ops must be greater than zero");
            process::exit(2);
        }
        if qty == 0 {
            eprintln!("--qty must be greater than zero");
            process::exit(2);
        }
        if min_price > max_price {
            eprintln!("--min-price must be <= --max-price");
            process::exit(2);
        }

        Self {
            ops,
            min_price,
            max_price,
            qty,
            pin_core,
            only,
        }
    }

    fn print_help_and_exit() -> ! {
        eprintln!(
            "Usage: cargo bench --bench engine_bench -- [--ops N] [--min-price N] [--max-price N] [--qty N] [--only GROUP] [--no-pin]"
        );
        eprintln!("Examples:");
        eprintln!("  cargo bench --bench engine_bench -- --ops 10000 --qty 1");
        eprintln!(
            "  cargo bench --bench engine_bench -- --ops 50000 --min-price 1 --max-price 100000 --qty 8"
        );
        eprintln!(
            "  cargo bench --bench engine_bench -- --only replace_flow --ops 300000 --min-price 1 --max-price 100000 --qty 1"
        );
        eprintln!(
            "  cargo bench --bench engine_bench -- --only replace_flip --ops 300000 --min-price 1 --max-price 100000 --qty 1"
        );
        eprintln!("Groups: all, match_hot, partial_fill, cancel_storm, replace_flow, replace_flip");
        process::exit(0);
    }

    #[inline(always)]
    fn mid_price(self) -> Price {
        let span = self.max_price as u64 - self.min_price as u64;
        self.min_price + (span / 2) as u32
    }

    #[inline(always)]
    fn next_price(self, current: Price) -> Price {
        if current < self.max_price {
            current + 1
        } else if current > self.min_price {
            current - 1
        } else {
            current
        }
    }

    #[inline(always)]
    fn match_depth(self) -> usize {
        self.ops.saturating_add(1_024)
    }

    #[inline(always)]
    fn match_capacity(self) -> usize {
        self.match_depth().saturating_add(1_024)
    }

    #[inline(always)]
    fn cancel_capacity(self) -> usize {
        self.ops.saturating_add(1_024)
    }

    #[inline(always)]
    fn replace_capacity(self) -> usize {
        64
    }

    #[inline(always)]
    fn partial_maker_qty(self) -> Qty {
        self.qty
            .saturating_mul(self.ops as u32)
            .saturating_add(self.qty)
    }
}

fn pin_to_first_core() {
    if let Some(core_id) = core_affinity::get_core_ids().and_then(|ids| ids.into_iter().next()) {
        let _ = core_affinity::set_for_current(core_id);
    }
}

fn core_book(config: &BenchConfig, max_orders: usize) -> OrderBook {
    OrderBook::new(BookConfig {
        min_price: config.min_price,
        max_price: config.max_price,
        max_orders,
    })
    .expect("benchmark book config")
}

fn adapter_book(config: &BenchConfig, max_orders: usize) -> MappedOrderBook {
    MappedOrderBook::with_capacity(core_book(config, max_orders), max_orders)
}

fn seeded_match_core(config: &BenchConfig) -> OrderBook {
    let mut book = core_book(config, config.match_capacity());
    let mut sink = NoopSink;
    let price = config.mid_price();

    for _ in 0..config.match_depth() {
        book.place_limit(Side::Sell, price, config.qty, &mut sink)
            .expect("seed sell side");
    }

    book
}

fn seeded_match_adapter(config: &BenchConfig) -> MappedOrderBook {
    let mut book = adapter_book(config, config.match_capacity());
    let mut sink = NoopSink;
    let price = config.mid_price();

    for order_id in 0..config.match_depth() as u64 {
        book.submit_limit(order_id, Side::Sell, price, config.qty, &mut sink)
            .expect("seed sell side");
    }

    book
}

fn seeded_partial_core(config: &BenchConfig) -> OrderBook {
    let mut book = core_book(config, 64);
    let mut sink = NoopSink;
    let price = config.mid_price();

    book.place_limit(Side::Sell, price, config.partial_maker_qty(), &mut sink)
        .expect("seed partial maker");

    book
}

fn seeded_partial_adapter(config: &BenchConfig) -> MappedOrderBook {
    let mut book = adapter_book(config, 64);
    let mut sink = NoopSink;
    let price = config.mid_price();

    book.submit_limit(0, Side::Sell, price, config.partial_maker_qty(), &mut sink)
        .expect("seed partial maker");

    book
}

fn seeded_cancel_core(config: &BenchConfig) -> (OrderBook, Vec<OrderHandle>) {
    let mut book = core_book(config, config.cancel_capacity());
    let mut sink = NoopSink;
    let mut handles = Vec::with_capacity(config.ops);
    let price = config.min_price;

    for _ in 0..config.ops {
        let handle = book
            .place_limit(Side::Buy, price, config.qty, &mut sink)
            .expect("seed cancel order")
            .resting
            .expect("resting handle");
        handles.push(handle);
    }

    (book, handles)
}

fn seeded_cancel_adapter(config: &BenchConfig) -> (MappedOrderBook, Vec<u64>) {
    let mut book = adapter_book(config, config.cancel_capacity());
    let mut sink = NoopSink;
    let mut order_ids = Vec::with_capacity(config.ops);
    let price = config.min_price;

    for order_id in 0..config.ops as u64 {
        book.submit_limit(order_id, Side::Buy, price, config.qty, &mut sink)
            .expect("seed cancel order");
        order_ids.push(order_id);
    }

    (book, order_ids)
}

fn seeded_replace_core(config: &BenchConfig) -> (OrderBook, OrderHandle, Price) {
    let mut book = core_book(config, config.replace_capacity());
    let mut sink = NoopSink;
    let price = config.min_price;
    let handle = book
        .place_limit(Side::Buy, price, config.qty, &mut sink)
        .expect("seed replace order")
        .resting
        .expect("resting handle");

    (book, handle, price)
}

fn seeded_replace_adapter(config: &BenchConfig) -> (MappedOrderBook, u64, Price) {
    let mut book = adapter_book(config, config.replace_capacity());
    let mut sink = NoopSink;
    let order_id = 0u64;
    let price = config.min_price;
    book.submit_limit(order_id, Side::Buy, price, config.qty, &mut sink)
        .expect("seed replace order");

    (book, order_id, price)
}

fn seeded_replace_flip_core(config: &BenchConfig) -> (OrderBook, OrderHandle, Side, Price) {
    let mut book = core_book(config, config.replace_capacity());
    let mut sink = NoopSink;
    let support_price = if config.min_price < config.max_price {
        config.mid_price()
    } else {
        config.min_price
    };
    let target_price = config.min_price;

    book.place_limit(Side::Buy, support_price, config.qty, &mut sink)
        .expect("seed support order");
    let handle = book
        .place_limit(Side::Buy, target_price, config.qty, &mut sink)
        .expect("seed flip order")
        .resting
        .expect("resting handle");

    (book, handle, Side::Sell, config.max_price)
}

fn seeded_replace_flip_adapter(config: &BenchConfig) -> (MappedOrderBook, u64, Side, Price) {
    let mut book = adapter_book(config, config.replace_capacity());
    let mut sink = NoopSink;
    let support_price = if config.min_price < config.max_price {
        config.mid_price()
    } else {
        config.min_price
    };
    let order_id = 0u64;

    book.submit_limit(1, Side::Buy, support_price, config.qty, &mut sink)
        .expect("seed support order");
    book.submit_limit(order_id, Side::Buy, config.min_price, config.qty, &mut sink)
        .expect("seed flip order");

    (book, order_id, Side::Sell, config.max_price)
}

fn bench_match_hot(c: &mut Criterion, config: &BenchConfig) {
    let mut group = c.benchmark_group("match_hot");
    group.throughput(Throughput::Elements(config.ops as u64));

    group.bench_function(BenchmarkId::new("core", "direct"), |b| {
        b.iter_batched(
            || seeded_match_core(config),
            |mut book| {
                let mut sink = NoopSink;
                let price = config.mid_price();
                for _ in 0..config.ops {
                    black_box(
                        book.place_limit(Side::Buy, price, config.qty, &mut sink)
                            .expect("core match"),
                    );
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.bench_function(BenchmarkId::new("adapter", "mapped"), |b| {
        b.iter_batched(
            || seeded_match_adapter(config),
            |mut book| {
                let mut sink = NoopSink;
                let price = config.mid_price();
                let start = config.match_depth() as u64;
                for order_id in start..start + config.ops as u64 {
                    black_box(
                        book.submit_limit(order_id, Side::Buy, price, config.qty, &mut sink)
                            .expect("adapter match"),
                    );
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.finish();
}

fn bench_partial_fill(c: &mut Criterion, config: &BenchConfig) {
    let mut group = c.benchmark_group("partial_fill");
    group.throughput(Throughput::Elements(config.ops as u64));

    group.bench_function(BenchmarkId::new("core", "direct"), |b| {
        b.iter_batched(
            || seeded_partial_core(config),
            |mut book| {
                let mut sink = NoopSink;
                let price = config.mid_price();
                for _ in 0..config.ops {
                    black_box(
                        book.place_limit(Side::Buy, price, config.qty, &mut sink)
                            .expect("core partial fill"),
                    );
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.bench_function(BenchmarkId::new("adapter", "mapped"), |b| {
        b.iter_batched(
            || seeded_partial_adapter(config),
            |mut book| {
                let mut sink = NoopSink;
                let price = config.mid_price();
                for order_id in 1..=config.ops as u64 {
                    black_box(
                        book.submit_limit(order_id, Side::Buy, price, config.qty, &mut sink)
                            .expect("adapter partial fill"),
                    );
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.finish();
}

fn bench_cancel_storm(c: &mut Criterion, config: &BenchConfig) {
    let mut group = c.benchmark_group("cancel_storm");
    group.throughput(Throughput::Elements(config.ops as u64));

    group.bench_function(BenchmarkId::new("core", "direct"), |b| {
        b.iter_batched(
            || seeded_cancel_core(config),
            |(mut book, handles)| {
                for handle in handles {
                    black_box(book.cancel(handle).expect("core cancel"));
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.bench_function(BenchmarkId::new("adapter", "mapped"), |b| {
        b.iter_batched(
            || seeded_cancel_adapter(config),
            |(mut book, order_ids)| {
                for order_id in order_ids {
                    black_box(book.cancel(order_id).expect("adapter cancel"));
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.finish();
}

fn bench_replace_flow(c: &mut Criterion, config: &BenchConfig) {
    let mut group = c.benchmark_group("replace_flow");
    group.throughput(Throughput::Elements(config.ops as u64));

    group.bench_function(BenchmarkId::new("core", "direct"), |b| {
        b.iter_batched(
            || seeded_replace_core(config),
            |(mut book, mut handle, mut price)| {
                let mut sink = NoopSink;
                for _ in 0..config.ops {
                    price = config.next_price(price);
                    let result = black_box(
                        book.replace_limit(handle, Side::Buy, price, config.qty, &mut sink)
                            .expect("core replace"),
                    );
                    handle = result.resting.expect("resting handle");
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.bench_function(BenchmarkId::new("adapter", "mapped"), |b| {
        b.iter_batched(
            || seeded_replace_adapter(config),
            |(mut book, order_id, mut price)| {
                let mut sink = NoopSink;
                for _ in 0..config.ops {
                    price = config.next_price(price);
                    black_box(
                        book.replace_limit(order_id, Side::Buy, price, config.qty, &mut sink)
                            .expect("adapter replace"),
                    );
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.finish();
}

fn bench_replace_flip(c: &mut Criterion, config: &BenchConfig) {
    let mut group = c.benchmark_group("replace_flip");
    group.throughput(Throughput::Elements(config.ops as u64));

    group.bench_function(BenchmarkId::new("core", "direct"), |b| {
        b.iter_batched(
            || seeded_replace_flip_core(config),
            |(mut book, mut handle, mut side, mut price)| {
                let mut sink = NoopSink;
                for _ in 0..config.ops {
                    let result = black_box(
                        book.replace_limit(handle, side, price, config.qty, &mut sink)
                            .expect("core replace flip"),
                    );
                    handle = result.resting.expect("resting handle");
                    side = side.opposite();
                    price = if side == Side::Buy {
                        config.min_price
                    } else {
                        config.max_price
                    };
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.bench_function(BenchmarkId::new("adapter", "mapped"), |b| {
        b.iter_batched(
            || seeded_replace_flip_adapter(config),
            |(mut book, order_id, mut side, mut price)| {
                let mut sink = NoopSink;
                for _ in 0..config.ops {
                    black_box(
                        book.replace_limit(order_id, side, price, config.qty, &mut sink)
                            .expect("adapter replace flip"),
                    );
                    side = side.opposite();
                    price = if side == Side::Buy {
                        config.min_price
                    } else {
                        config.max_price
                    };
                }
                black_box(book.resting_orders());
            },
            BatchSize::LargeInput,
        );
    });

    group.finish();
}

fn print_help_and_exit() -> ! {
    eprintln!(
        "Usage: cargo bench --bench engine_bench -- [--ops N] [--min-price N] [--max-price N] [--qty N] [--only GROUP] [--no-pin]"
    );
    eprintln!("Examples:");
    eprintln!("  cargo bench --bench engine_bench -- --ops 10000 --qty 1");
    eprintln!(
        "  cargo bench --bench engine_bench -- --ops 50000 --min-price 1 --max-price 100000 --qty 8"
    );
    eprintln!(
        "  cargo bench --bench engine_bench -- --only replace_flow --ops 300000 --min-price 1 --max-price 100000 --qty 1"
    );
    eprintln!(
        "  cargo bench --bench engine_bench -- --only replace_flip --ops 300000 --min-price 1 --max-price 100000 --qty 1"
    );
    eprintln!("Groups: all, match_hot, partial_fill, cancel_storm, replace_flow, replace_flip");
    process::exit(0);
}

fn main() {
    let config = if env::args().any(|arg| arg == "--help" || arg == "-h") {
        print_help_and_exit();
    } else {
        BenchConfig::parse()
    };

    if config.pin_core {
        pin_to_first_core();
    }

    let mut criterion = Criterion::default()
        .sample_size(10)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(1));

    if config.only.matches(BenchSelection::MatchHot) {
        bench_match_hot(&mut criterion, &config);
    }
    if config.only.matches(BenchSelection::PartialFill) {
        bench_partial_fill(&mut criterion, &config);
    }
    if config.only.matches(BenchSelection::CancelStorm) {
        bench_cancel_storm(&mut criterion, &config);
    }
    if config.only.matches(BenchSelection::ReplaceFlow) {
        bench_replace_flow(&mut criterion, &config);
    }
    if config.only.matches(BenchSelection::ReplaceFlip) {
        bench_replace_flip(&mut criterion, &config);
    }

    criterion.final_summary();
}
