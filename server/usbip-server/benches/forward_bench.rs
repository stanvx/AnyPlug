//! Benchmarks for the per-URB protocol work on the server.
//!
//! Run with: cargo bench -p usbip-server

use std::time::Duration;

use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};

use usbip_core::urb::{RetSubmit, UrbHeader};
use usbip_core::wire::encode_ret_submit;

fn encode_reply(c: &mut Criterion) {
    let mut group = c.benchmark_group("forward/encode_reply");
    for size in [64, 16 * 1024] {
        let data = vec![0xAB; size];
        let ret = RetSubmit { seqnum: 1, actual_length: size as u32, ..RetSubmit::default() };
        group.throughput(Throughput::Bytes(size as u64));
        group.bench_function(format!("{size}b"), |b| {
            b.iter(|| encode_ret_submit(black_box(&ret), &data, &[]))
        });
    }
    group.finish();
}

fn parse_header(c: &mut Criterion) {
    let header =
        UrbHeader::RetSubmit(RetSubmit { seqnum: 1, actual_length: 64, ..RetSubmit::default() })
            .to_bytes();
    c.bench_function("forward/parse_header", |b| b.iter(|| UrbHeader::parse(black_box(&header))));
}

criterion_group! {
    name = forward_benches;
    config = Criterion::default()
        .measurement_time(Duration::from_secs(3))
        .warm_up_time(Duration::from_secs(1))
        .sample_size(50);
    targets = encode_reply, parse_header,
}

criterion_main!(forward_benches);
