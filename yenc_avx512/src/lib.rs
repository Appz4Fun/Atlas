//! Single-pass NNTP body framing, yEnc decoding and reflected IEEE CRC-32.
//! Pass the body only (no yEnc header parsing). Advance by `bytes_consumed`
//! even on OutputFull. The suffix after a terminator belongs to the caller.
//!
//! ```
//! use yenc_avx512::{YencDecoder, StepStatus};
//! let mut decoder = YencDecoder::new();
//! let mut out = [0; 16];
//! let step = decoder.update(b"klm\r\n.\r\nnext", &mut out);
//! assert_eq!(step.status, StepStatus::Terminated);
//! assert_eq!(step.bytes_consumed, 8);
//! assert_eq!(&out[..step.bytes_written], b"ABC");
//! assert_eq!(decoder.finish(&mut []), Ok((0, 0xa3830348)));
//! ```

#[cfg(target_arch = "x86_64")]
mod simd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    NeedMoreInput,
    OutputFull,
    Terminated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepResult {
    pub bytes_consumed: usize,
    pub bytes_written: usize,
    pub status: StepStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishError {
    TrailingEscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Auto,
    Scalar,
    /// Falls back to Scalar on unsupported CPUs. Check [`YencDecoder::backend`].
    Avx512,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    LineStart,
    Dot,
    DotCr,
    Mid,
    Cr,
    End,
}

const POLY: u32 = 0xedb8_8320;
const TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut x = i as u32;
        let mut n = 0;
        while n < 8 {
            x = (x >> 1) ^ ((x & 1).wrapping_neg() & POLY);
            n += 1;
        }
        table[i] = x;
        i += 1;
    }
    table
};

fn crc_byte(crc: u32, byte: u8) -> u32 {
    (crc >> 8) ^ TABLE[((crc as u8) ^ byte) as usize]
}

/// Fixed-size state. No heap allocation or borrowed caller buffers.
pub struct YencDecoder {
    frame: Frame,
    escaped: bool,
    crc: u32,
    #[cfg(target_arch = "x86_64")]
    vector: Option<simd::Fold>,
}

impl Default for YencDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl YencDecoder {
    pub fn new() -> Self {
        Self::with_backend(Backend::Auto)
    }

    pub fn with_backend(backend: Backend) -> Self {
        #[cfg(not(target_arch = "x86_64"))]
        let _ = backend;
        Self {
            frame: Frame::LineStart,
            escaped: false,
            crc: !0,
            #[cfg(target_arch = "x86_64")]
            vector: (backend != Backend::Scalar && simd::available()).then(simd::Fold::new),
        }
    }

    pub fn backend(&self) -> Backend {
        #[cfg(target_arch = "x86_64")]
        if self.vector.is_some() {
            return Backend::Avx512;
        }
        Backend::Scalar
    }

    fn emit(&mut self, byte: u8, output: &mut [u8], written: &mut usize) -> bool {
        if !self.escaped && byte == b'=' {
            self.escaped = true;
            return true;
        }
        let Some(slot) = output.get_mut(*written) else {
            return false;
        };
        let decoded = byte.wrapping_sub(if self.escaped { 106 } else { 42 });
        self.escaped = false;
        *slot = decoded;
        *written += 1;
        #[cfg(target_arch = "x86_64")]
        if let Some(fold) = &mut self.vector {
            fold.push(decoded);
            return true;
        }
        self.crc = crc_byte(self.crc, decoded);
        true
    }

    /// Decode until input runs out, the next emission would overflow, or the
    /// terminator is consumed. Even empty output permits framing and escapes.
    /// A held dot can produce one byte without consuming the next input byte.
    pub fn update(&mut self, input: &[u8], output: &mut [u8]) -> StepResult {
        use Frame::*;
        let (mut i, mut w) = (0, 0);
        while i < input.len() && self.frame != End {
            #[cfg(target_arch = "x86_64")]
            if input.len() - i >= 64
                && output.len() - w >= 64
                && !self.has_pending_dot()
                && let Some(fold) = &mut self.vector
            {
                // SAFETY: only constructed after runtime feature detection.
                let (read, wrote) =
                    unsafe { fold.blocks(&mut self.frame, &mut self.escaped, &input[i..], &mut output[w..]) };
                i += read;
                w += wrote;
                continue;
            }
            let b = input[i];
            self.frame = match (self.frame, b) {
                (LineStart, b'.') => Dot,
                (Dot, b'\r') => DotCr,
                (DotCr, b'\n') => End,
                (Dot, b'.') => {
                    if !self.emit(b'.', output, &mut w) {
                        break;
                    }
                    Mid
                }
                (Dot | DotCr, _) => {
                    // A false alarm may need two slots. Commit only the held
                    // dot first, then process b normally (also handles CR/LF).
                    if !self.emit(b'.', output, &mut w) {
                        break;
                    }
                    self.frame = Mid;
                    continue;
                }
                (_, b'\r') => Cr,
                (Cr, b'\n') => LineStart,
                (_, b'\n') => Mid,
                _ => {
                    if !self.emit(b, output, &mut w) {
                        break;
                    }
                    Mid
                }
            };
            i += 1;
        }
        let status = if self.frame == End {
            StepStatus::Terminated
        } else if i == input.len() {
            StepStatus::NeedMoreInput
        } else {
            StepStatus::OutputFull
        };
        StepResult { bytes_consumed: i, bytes_written: w, status }
    }

    pub fn has_pending_dot(&self) -> bool {
        matches!(self.frame, Frame::Dot | Frame::DotCr)
    }

    fn checksum(&self) -> u32 {
        #[cfg(target_arch = "x86_64")]
        if let Some(fold) = &self.vector {
            // SAFETY: only constructed after runtime feature detection.
            return unsafe { fold.checksum() };
        }
        !self.crc
    }

    /// Flush at EOF. One byte of capacity always suffices. With no space and
    /// a pending dot, returns (0, final CRC including the dot) and leaves
    /// [`Self::has_pending_dot`] true. Retry with one byte to collect it.
    /// Successful flush closes the stream. Repeated finishes are idempotent.
    pub fn finish(&mut self, output: &mut [u8]) -> Result<(usize, u32), FinishError> {
        let mut written = 0;
        if self.has_pending_dot() {
            if !self.emit(b'.', output, &mut written) {
                let dot = b'.'.wrapping_sub(if self.escaped { 106 } else { 42 });
                return Ok((0, !crc_byte(!self.checksum(), dot)));
            }
        } else if self.escaped {
            return Err(FinishError::TrailingEscape);
        }
        self.frame = Frame::End;
        Ok((written, self.checksum()))
    }
}

/// Decode one entire body with the scalar state machine. Returns the decoded
/// bytes (also on error), input length consumed, and finalized CRC or EOF error.
pub fn decode_scalar_reference(input: &[u8]) -> (Vec<u8>, usize, Result<u32, FinishError>) {
    let mut decoder = YencDecoder::with_backend(Backend::Scalar);
    let mut out = vec![0; input.len()];
    let step = decoder.update(input, &mut out);
    let mut written = step.bytes_written;
    let result = decoder.finish(&mut out[written..]).map(|(n, crc)| {
        written += n;
        crc
    });
    out.truncate(written);
    (out, step.bytes_consumed, result)
}
