//! Run with cargo run --release --example bench.
use std::hint::black_box;
use std::time::Instant;
use yenc_avx512::{Backend, StepStatus, YencDecoder};

const SIZE: usize = 10 * 1024 * 1024;

// Build exactly SIZE wire bytes. Count '=' bytes (including escaped '=').
// A line contains 128 encoded bytes before dot stuffing, followed by CRLF.
fn stream(percent: usize) -> Vec<u8> {
    let mut seed = 0x9e37_79b9u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize
    };
    let mut data = Vec::with_capacity(SIZE + 132);
    while data.len() < SIZE {
        let mut col = 0;
        while col < 128 {
            let r = random();
            if percent == 40 && r % 100 < 21 {
                let run = (2 + random() % 2).min(128 - col);
                data.extend(std::iter::repeat_n(b'=', run));
                col += run;
            } else if percent == 2 && col < 127 && r % 100 < 2 {
                data.extend([b'=', [64, 74, 77, 125][random() % 4]]);
                col += 2;
            } else {
                let b = match (r >> 16) as u8 {
                    0 | 10 | 13 | 61 => b'Z',
                    b'.' if percent == 0 => b'X',
                    b'.' if col == 0 => {
                        data.push(b'.');
                        b'.'
                    }
                    other => other,
                };
                data.push(b);
                col += 1;
            }
        }
        data.extend(b"\r\n");
    }
    data.truncate(SIZE);
    // Make the cut a complete escape pair if it interrupted a run.
    let last = data.iter().rposition(|b| !matches!(b, b'\r' | b'\n')).unwrap();
    if data[last] == b'=' {
        data[last] = b'Z';
    }
    data
}

fn decode(backend: Backend, data: &[u8], output: &mut [u8]) -> (usize, u32) {
    let mut d = YencDecoder::with_backend(backend);
    let step = d.update(data, output);
    assert_eq!(step.status, StepStatus::NeedMoreInput);
    let (extra, crc) = d.finish(&mut output[step.bytes_written..]).unwrap();
    (step.bytes_written + extra, crc)
}

fn main() {
    let backend = YencDecoder::new().backend();
    println!("Auto selected {backend:?}, median of 11 runs, {SIZE} input bytes");
    for (name, percent) in [("realistic", 2), ("torture", 40), ("clean", 0)] {
        let data = stream(percent);
        let mut out = vec![0; SIZE];
        let mut expected = vec![0; SIZE];
        let result = decode(Backend::Scalar, &data, &mut expected);
        assert_eq!(decode(backend, &data, &mut out), result);
        assert_eq!(out[..result.0], expected[..result.0]);
        let equals = data.iter().filter(|&&b| b == b'=').count();
        println!(
            "{name} ({:.2}% '=', {} decoded bytes, CRC {:08x})",
            100.0 * equals as f64 / SIZE as f64,
            result.0,
            result.1
        );
        let mut baseline = 0.0;
        for choice in [Backend::Scalar, backend] {
            let mut times = [0.0; 11];
            for time in &mut times {
                let start = Instant::now();
                let check = decode(choice, black_box(&data), black_box(&mut out));
                black_box(&out);
                *time = start.elapsed().as_secs_f64();
                assert_eq!(check, result);
            }
            times.sort_by(f64::total_cmp);
            let t = times[times.len() / 2];
            if choice == Backend::Scalar {
                baseline = t;
            }
            let rate = |n: usize| n as f64 / t / (1u64 << 30) as f64;
            println!(
                "  {choice:?}: {:.3} GiB/s input, {:.3} GiB/s decoded, {:.2}x",
                rate(SIZE),
                rate(result.0),
                baseline / t
            );
            if backend == Backend::Scalar {
                break;
            }
        }
    }
}
