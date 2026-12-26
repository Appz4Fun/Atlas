use yenc_avx512::{Backend, FinishError, StepStatus, YencDecoder, decode_scalar_reference};

fn decoder() -> YencDecoder {
    let decoder = YencDecoder::with_backend(Backend::Avx512);
    assert_eq!(decoder.backend(), YencDecoder::new().backend());
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx512f")
        && is_x86_feature_detected!("avx512bw")
        && is_x86_feature_detected!("avx512vl")
        && is_x86_feature_detected!("avx512vbmi")
        && is_x86_feature_detected!("avx512vbmi2")
        && is_x86_feature_detected!("vpclmulqdq")
        && is_x86_feature_detected!("pclmulqdq")
        && is_x86_feature_detected!("popcnt")
    {
        assert_eq!(decoder.backend(), Backend::Avx512);
    } else {
        assert_eq!(decoder.backend(), Backend::Scalar);
    }
    #[cfg(not(target_arch = "x86_64"))]
    assert_eq!(decoder.backend(), Backend::Scalar);
    decoder
}

fn compare(data: &[u8], chunk: usize, capacity: usize) {
    let (expected, consumed, crc) = decode_scalar_reference(data);
    let mut d = decoder();
    let mut scalar = YencDecoder::with_backend(Backend::Scalar);
    let mut out = vec![0xa5; capacity.max(1) + 2];
    let mut control = out.clone();
    let (mut i, mut w) = (0, 0);
    let mut retry = false;
    while i < data.len() {
        let end = (i + chunk).min(data.len());
        let cap = if retry { 1 } else { capacity };
        let step = d.update(&data[i..end], &mut out[1..=cap]);
        let other = scalar.update(&data[i..end], &mut control[1..=cap]);
        assert_eq!(step, other, "input {i}..{end}, output {cap}");
        assert_eq!(out, control);
        assert_eq!(&out[1..=step.bytes_written], &expected[w..w + step.bytes_written]);
        w += step.bytes_written;
        i += step.bytes_consumed;
        if step.status == StepStatus::Terminated {
            assert_eq!(d.update(&data[i..], &mut out).bytes_consumed, 0);
            break;
        }
        retry = cap == 0 && step.status == StepStatus::OutputFull;
        assert!(retry || step.bytes_written + step.bytes_consumed != 0);
    }
    assert_eq!(i, consumed);
    let pending = d.has_pending_dot();
    assert_eq!(d.finish(&mut []), crc.map(|c| (0, c)));
    assert_eq!(d.has_pending_dot(), pending);
    let result = d.finish(&mut out[..1]);
    assert_eq!(result, crc.map(|c| (pending as usize, c)));
    assert_eq!(&expected[w..], &out[..pending as usize]);
    assert_eq!(d.finish(&mut []), crc.map(|c| (0, c)));
}

#[test]
fn known_answers() {
    let cases: &[(&[u8], &[u8], usize)] = &[
        (b".\r\nnext", b"", 3),
        (b"==", &[0xd3], 2),
        (b"===X", &[0xd3, 0xee], 4),
        (b"=\r\n..\r\n", &[0xc4], 7),
        (b".\rX", &[4, 46], 3),
        (b"..\r\n", &[4], 4),
        (b"...\r\n", &[4, 4], 5),
        (b".\n", &[4], 2),
        (b"\r.\r\n", &[4], 4),
        (b"=.\r\n", &[0xc4], 4),
        (b"\r\n.\r\r\n.\r\n", &[4], 9),
        (b"\n.\r\n", &[4], 4),
    ];
    for &(data, output, n) in cases {
        let (bytes, used, _) = decode_scalar_reference(data);
        assert_eq!(bytes, output);
        assert_eq!(used, n);
        compare(data, 1, 1);
        let mut padded = data.to_vec();
        padded.extend_from_slice(&[42; 160]);
        compare(&padded, 512, 512);
    }
    assert_eq!(decode_scalar_reference(b"=\r\n.\r\nsuffix"), (vec![], 6, Err(FinishError::TrailingEscape)));
    let wire: Vec<_> = b"123456789".iter().map(|b| b + 42).collect();
    assert_eq!(decode_scalar_reference(&wire).2, Ok(0xcbf4_3926));
    // Independent bitwise CRC at and around every fold boundary.
    let mut crc = u32::MAX;
    for len in 0..=512 {
        let mut d = decoder();
        let input: Vec<_> = (0..len).map(|i| 70 + (i % 180) as u8).collect();
        let step = d.update(&input, &mut [0; 512]);
        assert_eq!(step.bytes_written, len);
        assert_eq!(d.finish(&mut []), Ok((0, !crc)), "len {len}");
        crc ^= 28 + (len % 180) as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb8_8320 } else { 0 };
        }
    }
}

#[test]
fn consecutive_equals() {
    for offset in 0..=65 {
        for len in 1..=135 {
            let mut wire = vec![b'A'; offset];
            wire.extend(std::iter::repeat_n(b'=', len));
            wire.extend_from_slice(&[b'X'; 128]);
            compare(&wire, 512, 512);
            compare(&wire, 65, 127);
        }
    }
    let mut empty_block = vec![b'='; 63];
    empty_block.extend_from_slice(&[b'\r'; 130]);
    empty_block.extend_from_slice(&[b'X'; 80]);
    compare(&empty_block, 512, 512);
}

#[test]
fn terminators_and_false_alarms() {
    for offset in 0usize..=130 {
        // A genuine line start at byte 1 requires a CR in an earlier call.
        let mut prefix = vec![b'A'; offset.saturating_sub(2usize)];
        if offset != 0 {
            prefix.extend_from_slice(b"\r\n");
        }
        for suffix in [
            &b".\r\n"[..],
            b".\rX",
            b"..\r\n",
            b"...\r\n",
            b".\n",
            b"\r.\r\n",
            b"=.\r\n",
            b"=\r\n.\r\n",
            b"=\r\n..\r\n",
            b".\r\r\n",
            b".",
            b".\r",
        ] {
            let mut data = prefix.clone();
            data.extend_from_slice(suffix);
            compare(&data, 512, 512);
            data.extend_from_slice(b"X\r\n.\r\n");
            data.extend_from_slice(&[42; 128]);
            compare(&data, 512, 512);
            compare(&data, 1, 1);
            if offset == 1 {
                let mut d = decoder();
                d.update(b"\r", &mut []);
                let step = d.update(&data[1..], &mut [0; 512]);
                assert_eq!(step.bytes_consumed + 1, decode_scalar_reference(&data).1);
            }
        }
        let mut d = decoder();
        d.update(&prefix, &mut [0; 256]);
        for b in b".\r" {
            assert_eq!(d.update(&[*b], &mut []).status, StepStatus::NeedMoreInput);
        }
        let end = d.update(b"\ntrailing", &mut []);
        assert_eq!(end.status, StepStatus::Terminated);
        assert_eq!(end.bytes_consumed, 1);
    }
}

#[test]
fn backpressure_matrix() {
    let base = b"=A\r\n..===X\r\n.\rX.\n=\r\n..X\r\n.\r\r\n...==\r\n".repeat(21);
    for cap in [0, 1, 2, 7, 15, 31, 32, 63, 64, 65, 127, 128] {
        for chunk in [1, 3, 17, 63, 64, 65, 127, 257] {
            for suffix in [&b".\r\nsuffix"[..], b"=", b".", b".\r", b"=\r\n.", b"=\r\n.\r\n"] {
                let mut data = base.clone();
                data.extend_from_slice(suffix);
                compare(&data, chunk, cap);
            }
        }
    }
}

#[test]
fn seeded_streams() {
    let mut seed = 0x12cd_789a_e317_4fd2u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize
    };
    for trial in 0..10_000 {
        let size = if trial == 0 { 65536 } else { next() % 65537 };
        let mut data = Vec::with_capacity(size);
        for _ in 0..size {
            let n = next();
            let mut b = match n % 16 {
                0..=4 => b'=',
                5..=6 => b'.',
                7..=8 => b'\r',
                9..=10 => b'\n',
                _ => (n >> 16) as u8,
            };
            // Keep most streams long instead of repeatedly testing short prefixes.
            if trial % 4 != 1 && b == b'\n' && data.ends_with(b".\r") {
                b = b'=';
            }
            data.push(b);
        }
        compare(&data, 1 + next() % 1536, 1 + next() % 1024);
    }
}
