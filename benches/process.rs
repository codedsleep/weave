//! How fast a pane takes PTY output.
//!
//! `compose` measures reading a pane; this measures writing one. The workload
//! is a recorded nvim session fed in chunks the size of a PTY read, which is
//! how the server sees a program repaint: the emulator parses each chunk, and
//! a frame then reads the grid.

use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};
use weave::backend::PaneId;
use weave::term::pane::Pane;
use weave::term::surface::Surface;

const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/nvim_session.raw");

/// The PTY read size in `backend/native.rs`.
const CHUNK: usize = 8192;

const COLS: u16 = 120;
const ROWS: u16 = 40;

/// How many times the fixture is replayed per iteration, so one iteration is
/// long enough to time and the pane is repainted over its own old contents.
const REPLAYS: usize = 8;

fn bench_process(c: &mut Criterion) {
    let mut group = c.benchmark_group("process");
    group.throughput(Throughput::Bytes((FIXTURE.len() * REPLAYS) as u64));

    // Several chunks arrive between two frames when a program floods.
    group.bench_function("read_once", |b| {
        let mut surface = Surface::new(COLS, ROWS);
        b.iter(|| {
            let mut pane = Pane::new(PaneId(1), COLS, ROWS);
            for _ in 0..REPLAYS {
                for chunk in FIXTURE.chunks(CHUNK) {
                    black_box(pane.process(black_box(chunk)));
                }
            }
            pane.cells_into(&mut surface, 0, 0);
            black_box(&surface);
        });
    });

    // The other extreme: a frame after every read.
    group.bench_function("read_every_chunk", |b| {
        let mut surface = Surface::new(COLS, ROWS);
        b.iter(|| {
            let mut pane = Pane::new(PaneId(1), COLS, ROWS);
            for _ in 0..REPLAYS {
                for chunk in FIXTURE.chunks(CHUNK) {
                    black_box(pane.process(black_box(chunk)));
                    pane.cells_into(&mut surface, 0, 0);
                }
            }
            black_box(&surface);
        });
    });

    group.finish();
}

criterion_group!(benches, bench_process);
criterion_main!(benches);
