#![cfg(feature = "std")]

use std::collections::BTreeMap;

#[global_allocator]
static GLOBAL: mi_alloc::VzAlloc = mi_alloc::VzAlloc;

#[test]
fn native_ring_transfer_with_tls_teardown_and_purge() {
    use std::sync::{mpsc, Arc, Barrier};

    const WORKERS: usize = 4;
    const BATCH: usize = 128;
    const ROUNDS: usize = 16;
    let sizes = [24, 64, 512, 4096, 8192, 16384];
    for wave in 0..8 {
        let gate = Arc::new(Barrier::new(WORKERS));
        let (senders, receivers): (Vec<_>, Vec<_>) = (0..WORKERS)
            .map(|_| mpsc::sync_channel::<Vec<(u8, Vec<u8>)>>(1))
            .unzip();
        let mut workers = Vec::new();
        for (id, rx) in receivers.into_iter().enumerate() {
            let tx = senders[(id + 1) % WORKERS].clone();
            let gate = gate.clone();
            workers.push(std::thread::spawn(move || {
                gate.wait();
                let mut count = 0;
                for round in 0..ROUNDS {
                    let payload = (0..BATCH)
                        .map(|i| {
                            let tag = (i + id * 31 + wave + round) as u8;
                            let size = sizes[(i + round) % sizes.len()];
                            (tag, vec![tag; size])
                        })
                        .collect();
                    tx.send(payload).unwrap();
                    for (tag, block) in rx.recv().unwrap() {
                        assert!(block.iter().all(|&b| b == tag));
                        count += 1;
                    }
                    if (round + id) % 4 == 0 {
                        mi_alloc::tls::tls_collect(true);
                    }
                }
                count
            }));
        }
        drop(senders);
        for worker in workers {
            assert_eq!(worker.join().unwrap(), BATCH * ROUNDS);
        }
    }
}

#[test]
fn std_collections_and_realloc() {
    let mut vec = Vec::with_capacity(4);
    for i in 0..10_000usize {
        vec.push(i);
    }
    assert_eq!(vec.iter().sum::<usize>(), (0..10_000usize).sum::<usize>());

    let mut s = String::from("vzalloc-");
    for _ in 0..200 {
        s.push_str("mimalloc-v3-");
    }
    assert!(s.starts_with("vzalloc-"));

    let zeroed = vec![0u8; 128 * 1024];
    assert!(zeroed.iter().all(|&b| b == 0));

    let mut map = BTreeMap::new();
    for k in 0..1_000usize {
        map.insert(k, k * 3);
    }
    assert_eq!(map.get(&777), Some(&(777 * 3)));

    let boxed = Box::new([0x5Au8; 4096]);
    assert!(boxed.iter().all(|&b| b == 0x5A));
}

#[test]
fn multithreaded_std_alloc_and_cross_thread_drop() {
    let mut handles = Vec::new();
    for t in 0..4usize {
        handles.push(std::thread::spawn(move || {
            let mut items = Vec::with_capacity(256);
            for i in 0..256usize {
                let b = Box::new([(t + i) as u8; 256]);
                items.push(b);
            }
            items
        }));
    }

    let mut received = Vec::new();
    for h in handles {
        received.extend(h.join().expect("worker join"));
    }
    assert_eq!(received.len(), 1024);
    drop(received);

    let stats = mi_alloc::tls::global_subproc_stats();
    assert!(stats.active_pages > 0);
}

#[test]
fn native_options_before_first_allocation() {
    use mi_alloc::{option_get, tls, MiOption};
    if std::env::var_os("VZALLOC_OPTIONS_CHILD").is_some() {
        assert_eq!(option_get(MiOption::GuardedSampleSeed), 123);
        assert_eq!(option_get(MiOption::PurgeDecommits), 0);
        let before = tls::global_subproc_stats().guarded_allocs;
        let p = tls::tls_alloc(48);
        assert!(!p.is_null());
        assert!(tls::global_subproc_stats().guarded_allocs > before);
        // SAFETY: p is the live guarded allocation from sample_guarded_layout.
        unsafe {
            tls::tls_dealloc(p);
        }
        let mut profile = [0; 131072];
        assert!(tls::global_profile(&mut profile).unwrap() > 128);
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "native_options_before_first_allocation"])
        .env("VZALLOC_OPTIONS_CHILD", "1")
        .env("MIMALLOC_GUARDED_SAMPLE_SEED", "123")
        .env("MIMALLOC_GUARDED_SAMPLE_RATE", "1")
        .env("MIMALLOC_PURGE_DECOMMITS", "no")
        .env("MIMALLOC_PROFILE_SAMPLE_PERIOD", "1")
        .env("MIMALLOC_SHOW_STATS", "yes")
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    assert!(String::from_utf8_lossy(&child.stderr).contains("heap stats:"));
}
