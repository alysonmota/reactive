//! One scenario per process, so that Callgrind collects only inside `roi`.
//! `check.py` runs every scenario and divides by the work each iteration does.
use reactive::{Memo, OwnerHandle, Runtime, Signal};
use std::{cell::Cell, hint::black_box, rc::Rc};

/// Callgrind collects only inside this function.
#[unsafe(no_mangle)]
#[inline(never)]
pub fn roi(iters: u64, step: &mut dyn FnMut(u64)) {
    for i in 0..iters {
        step(black_box(i + 1));
    }
}

fn memo(rt: &Runtime, o: OwnerHandle, f: impl Fn(&Runtime) -> u64 + 'static) -> Memo<u64> {
    rt.with_owner(o, |rt| rt.memo_infallible(move |rt| f(rt)))
        .unwrap()
}
fn signal(rt: &Runtime, o: OwnerHandle, v: u64) -> Signal<u64> {
    rt.with_owner(o, |rt| rt.signal(v)).unwrap()
}
fn effect(rt: &Runtime, o: OwnerHandle, leaf: Memo<u64>, out: Rc<Cell<u64>>) {
    rt.with_owner(o, |rt| {
        rt.effect_infallible(move |rt| out.set(leaf.try_get_copy(rt).unwrap()))
    })
    .unwrap();
}

fn build(
    rt: &Runtime,
    o: OwnerHandle,
    shape: &str,
    n: usize,
    input: Signal<u64>,
    out: &Rc<Cell<u64>>,
) -> Memo<u64> {
    let cut = shape == "cut";
    let leaves = match shape {
        "chain" | "cut" | "lazy" => {
            let mut tail = memo(rt, o, move |rt| {
                let v = input.try_get_copy(rt).unwrap();
                if cut { 1 } else { v + 1 }
            });
            for _ in 1..n {
                let p = tail;
                tail = memo(rt, o, move |rt| p.try_get_copy(rt).unwrap() + 1);
            }
            vec![tail]
        }
        "diamond" | "conditional" => {
            let a = signal(rt, o, 1);
            let b = signal(rt, o, 2);
            let cond = shape == "conditional";
            let branches: Vec<_> = (0..n)
                .map(|i| {
                    memo(rt, o, move |rt| {
                        let v = input.try_get_copy(rt).unwrap();
                        if cond {
                            let s = if v.is_multiple_of(2) { a } else { b };
                            s.try_get_copy(rt).unwrap() + i as u64
                        } else {
                            v + i as u64
                        }
                    })
                })
                .collect();
            vec![memo(rt, o, move |rt| {
                branches.iter().map(|m| m.try_get_copy(rt).unwrap()).sum()
            })]
        }
        "fanout" => (0..n)
            .map(|_| memo(rt, o, move |rt| input.try_get_copy(rt).unwrap()))
            .collect(),
        _ => unreachable!(),
    };
    let tail = leaves[0];
    if shape != "lazy" {
        for leaf in leaves {
            effect(rt, o, leaf, out.clone());
        }
    }
    tail
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (scenario, iters): (&str, u64) = (&args[1], args[2].parse().unwrap());
    const N: usize = 256;
    let rt = Runtime::new();
    let root = rt.create_root().unwrap();
    let input = signal(&rt, root, 0);
    let out = Rc::new(Cell::new(0));
    let mut step: Box<dyn FnMut(u64) + '_> = match scenario {
        "sig_read" => Box::new(|_| {
            black_box(input.try_get_copy(black_box(&rt)).unwrap());
        }),
        "sig_read_hook" => {
            rt.set_request_flush_hook(|_| {}).unwrap();
            let rt = &rt;
            Box::new(move |_| {
                black_box(input.try_get_copy(black_box(rt)).unwrap());
            })
        }
        "memo_read" => {
            let m = memo(&rt, root, move |rt| input.try_get_copy(rt).unwrap() + 1);
            black_box(m.try_get_copy(&rt).unwrap());
            Box::new(move |_| {
                black_box(m.try_get_copy(black_box(&rt)).unwrap());
            })
        }
        "sig_write" => Box::new(|v| input.try_set(&rt, v).unwrap()),
        "sig_write_eq" => Box::new(|_| input.try_set(&rt, black_box(0)).unwrap()),
        "create_dispose" => Box::new(|_| {
            let o = rt.with_owner(root, |rt| rt.create_owner(root)).unwrap();
            build(&rt, o, "chain", N, input, &out);
            rt.flush(Default::default()).unwrap();
            rt.dispose(o).unwrap();
        }),
        // Small-graph lifecycle: fixed owner and effect cost is not diluted.
        "owner_effect" => Box::new(|_| {
            let o = rt.with_owner(root, |rt| rt.create_owner(root)).unwrap();
            let out = out.clone();
            rt.with_owner(o, |rt| {
                rt.effect_infallible(move |rt| out.set(input.try_get_copy(rt).unwrap()))
            })
            .unwrap();
            rt.flush(Default::default()).unwrap();
            rt.dispose(o).unwrap();
        }),
        // A new runtime per iteration: growth of its arrays and cold buffer pools.
        "fresh_graph" => Box::new(|_| {
            let rt = Runtime::new();
            let root = rt.create_root().unwrap();
            let input = signal(&rt, root, 0);
            build(&rt, root, "chain", 8, input, &out);
            rt.flush(Default::default()).unwrap();
            drop(black_box(rt));
        }),
        "create_dispose_small" => Box::new(|_| {
            let o = rt.with_owner(root, |rt| rt.create_owner(root)).unwrap();
            build(&rt, o, "chain", 8, input, &out);
            rt.flush(Default::default()).unwrap();
            rt.dispose(o).unwrap();
        }),
        shape => {
            let tail = build(&rt, root, shape, N, input, &out);
            let lazy = shape == "lazy";
            let rt = &rt;
            Box::new(move |v| {
                input.try_set(rt, v).unwrap();
                if lazy {
                    black_box(tail.try_get_copy(rt).unwrap());
                } else {
                    black_box(rt.flush(Default::default()).unwrap());
                }
            })
        }
    };
    // Warm up so steady-state capacities are already allocated.
    for i in 0..16 {
        step(1_000_000_000 + i);
    }
    roi(iters, &mut step);
}
