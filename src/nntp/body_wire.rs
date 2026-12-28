//! BODY ownership is bounded independently of overview/header admission.
use super::*;
use nntp_rs::reader::{BodyBudget, BodyFrame as Frame, BodyStep};

const LIMIT_MESSAGE: &str = "NNTP body exceeds article admission";
pub(super) fn limit_error() -> NntpError {
    NntpError::Protocol(LIMIT_MESSAGE.into())
}
pub(super) fn is_limit(error: &NntpError) -> bool {
    matches!(error,NntpError::Protocol(message) if message==LIMIT_MESSAGE)
}
pub(super) fn default_limit() -> usize {
    crate::config::PostprocessConfig::default().body_max_bytes as usize
}

pub(super) use nntp_rs::article_lines::BodyLines as Decoder;

// Grow geometrically within admission. A peer's declared size never
// participates, even for a single line or a truncated prefix.
fn reserve_line(out: &mut Vec<u8>, additional: usize, limit: usize) {
    let required = out.len() + additional;
    if required > out.capacity() {
        let target = required.max(out.capacity().saturating_mul(2)).min(limit);
        out.reserve_exact(target - out.len());
    }
}

impl Conn {
    /// Calls the consumer only after per-line, aggregate encoded bytes and
    /// row metadata admission. No Vec<Vec> or joined-body copy is retained.
    pub(super) async fn body_lines(
        &mut self,
        status: &str,
        max: usize,
        rows_max: usize,
        mut line: impl FnMut(&[u8]) -> bool,
    ) -> Result<bool> {
        let result = self.body_lines_in(status, max, rows_max, &mut line).await;
        if result.is_err() || matches!(result, Ok(false)) {
            self.poisoned = true;
        }
        result
    }
    async fn body_lines_in(
        &mut self,
        status: &str,
        max: usize,
        rows_max: usize,
        line: &mut impl FnMut(&[u8]) -> bool,
    ) -> Result<bool> {
        if !nntp_rs::reader::compressed_reply(status) {
            let mut budget = BodyBudget::new(max, rows_max);
            loop {
                match self
                    .with_line_capped(budget.line_limit(), |bytes| budget.line(&bytes, line))
                    .await?
                    .flatten()
                    .ok_or_else(limit_error)?
                {
                    BodyStep::Continue => {}
                    BodyStep::End => return Ok(true),
                    BodyStep::Stop => return Ok(false),
                }
            }
        }
        let mut frame = Frame::new(max, rows_max).ok_or_else(limit_error)?;
        let mut inflater = Inflater::default();
        let mut wire = 0usize;
        loop {
            if frame.terminated() && inflater.finished() {
                return Ok(true);
            }
            let terminated = frame.terminated();
            let limit = if terminated { STREAM_END_WAIT } else { self.timeout };
            let before = frame.expanded();
            let result = self
                .with_chunk(limit, |chunk| {
                    wire = wire.checked_add(chunk.len()).ok_or_else(limit_error)?;
                    if wire > frame.max_expanded().saturating_add(64 * 1024) {
                        return Err(limit_error());
                    }
                    inflater.feed_body(chunk, &mut frame, line)
                })
                .await;
            match result {
                Err(error) if terminated && error.is_timeout() => {
                    self.poisoned = true;
                    return Ok(true);
                }
                other => {
                    if !other?? {
                        return Ok(false);
                    }
                }
            }
            self.text += (frame.expanded() - before) as u64;
        }
    }
    pub(super) async fn decoded_body(&mut self, status: &str, max: usize, prefix: bool) -> Result<(Vec<u8>, bool)> {
        let mut decoder = Decoder::new(max);
        let mut prefix_wire = 0usize;
        let result = self
            .body_lines(status, max, if prefix { max / 2 + 1 } else { max / 16 + 1 }, |line| {
                if prefix {
                    let Some(next) = prefix_wire.checked_add(line.len()).and_then(|n| n.checked_add(2)) else {
                        return false;
                    };
                    if next > max.saturating_add(2) {
                        return false;
                    }
                    prefix_wire = next;
                }
                let accepted = decoder.line(line);
                accepted && (!prefix || prefix_wire < max)
            })
            .await;
        match result {
            Ok(whole) => Ok((decoder.finish(), whole)),
            Err(error) if prefix && is_limit(&error) => Ok((decoder.finish(), false)),
            Err(error) => Err(error),
        }
    }
    pub(super) async fn raw_body(&mut self, status: &str, max: usize, prefix: bool) -> Result<(Vec<u8>, bool)> {
        let mut out = Vec::new();
        let result = self
            .body_lines(status, max, max.saturating_add(1), |line| {
                if line.len().checked_add(1).is_none_or(|n| n > max.saturating_sub(out.len())) {
                    return false;
                }
                reserve_line(&mut out, line.len() + 1, max);
                out.extend_from_slice(line);
                out.push(b'\n');
                true
            })
            .await;
        match result {
            Ok(whole) => Ok((out, whole)),
            Err(error) if prefix && is_limit(&error) => Ok((out, false)),
            Err(error) => Err(error),
        }
    }
}

/// Bound the compatibility/AI aggregate before Vec growth or leaf retention.
/// Active indexing uses stream_headers and does not call this collector.
pub(super) fn append_headers(out: &mut Vec<Overview>, rows: Vec<Overview>, owned: &mut usize) -> Result<()> {
    let mut next = *owned;
    for row in &rows {
        let text = [&row.subject, &row.from, &row.date, &row.message_id, &row.references]
            .into_iter()
            .try_fold(0usize, |sum, value| sum.checked_add(value.capacity()))
            .ok_or_else(overview_budget)?;
        let charge = text.checked_add(4 * std::mem::size_of::<Overview>()).ok_or_else(overview_budget)?;
        next = next.checked_add(charge).ok_or_else(overview_budget)?;
        if next > crate::nxv_store::store::FETCH_HEADROOM {
            return Err(overview_budget());
        }
    }
    out.reserve_exact(rows.len());
    out.extend(rows);
    *owned = next;
    Ok(())
}

impl Inflater {
    /// BODY-only event adapter; the shared overview inflater and its limits
    /// remain unchanged. No advertised yEnc size or compression ratio reserves.
    fn feed_body(&mut self, input: &[u8], frame: &mut Frame, consumer: &mut impl FnMut(&[u8]) -> bool) -> Result<bool> {
        self.0.feed(input, frame.max_expanded(), &mut |chunk, _| frame.push(chunk, consumer)).map_err(|e| match e {
            nntp_rs::compressed::InflateError::Limit => limit_error(),
            nntp_rs::compressed::InflateError::Invalid(s) => NntpError::Decompress(s),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn compressed_unterminated_line_never_retains_past_payload_plus_wire_framing() {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
        encoder.write_all(&[b'x'; 80]).unwrap();
        let wire = encoder.finish().unwrap();
        let mut inflater = Inflater::default();
        let mut frame = Frame::new(32, 33).unwrap();
        let mut seen = 0;
        let mut refused = false;
        let mut callback = |_: &[u8]| -> bool { panic!("an unterminated oversized line cannot reach a consumer") };
        for byte in wire.chunks(1) {
            let result = inflater.feed_body(byte, &mut frame, &mut callback);
            seen = seen.max(frame.line_capacity());
            assert!(frame.line_capacity() <= 35, "only dot-stuffing and CRLF may exceed the admitted payload");
            if let Err(error) = result {
                assert!(is_limit(&error));
                refused = true;
                break;
            }
        }
        assert!(seen > 0, "the test must observe actual partial-line retention before refusal");
        assert!(refused);
    }
    #[test]
    fn compressed_multiline_and_plain_terminator_after_stream_preserve_exact_rows() {
        for inside in [true, false] {
            let text = if inside { b"a\r\n..b\r\n.\r\n".as_slice() } else { b"a\r\n..b\r\n".as_slice() };
            let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(text).unwrap();
            let mut wire = encoder.finish().unwrap();
            if !inside {
                wire.extend(b".\r\n");
            }
            let mut inflater = Inflater::default();
            let mut frame = Frame::new(8, 9).unwrap();
            let mut rows = Vec::new();
            let mut callback = |line: &[u8]| {
                rows.push(line.to_vec());
                true
            };
            for bytes in wire.chunks(1) {
                assert!(inflater.feed_body(bytes, &mut frame, &mut callback).unwrap());
            }
            assert!(frame.terminated() && inflater.finished());
            assert_eq!(rows, [b"a".to_vec(), b".b".to_vec()]);
        }
    }
}
