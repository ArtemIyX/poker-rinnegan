//! Bounded independent Zstandard frames over canonical checkpoint payload bytes.
use std::io::{Read, Write};

use serde::{Deserialize, Serialize};
use zstd::zstd_safe::{self, CParameter, DParameter};

use crate::{
    StoreError,
    capacity::check,
    codec::{CodecError, HEADER_BYTES},
};

pub const CHUNK_BYTES: usize = 1024 * 1024;
/// Fixed reservation for raw and encoded buffers, Zstandard contexts and
/// workspace for levels 1 and 3 with windowLog capped at 20.
pub const COMPRESSION_SCRATCH_BYTES: usize = 16 * 1024 * 1024;
// The diagnostic conversion path may hold two decoders simultaneously.
const DECODER_SCRATCH_BYTES: usize = COMPRESSION_SCRATCH_BYTES / 2;
const FRAME_PREFIX_BYTES: usize = 8;
const WINDOW_LOG: u32 = 20;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckpointCodec {
    #[default]
    Uncompressed,
    Zstd1,
    Zstd3,
}

impl CheckpointCodec {
    fn level(self) -> Result<i32, CodecError> {
        match self {
            Self::Zstd1 => Ok(1),
            Self::Zstd3 => Ok(3),
            Self::Uncompressed => Err(CodecError::Invalid("uncompressed frame codec")),
        }
    }

    pub const fn scratch_bytes(self) -> usize {
        match self {
            Self::Uncompressed => 0,
            _ => COMPRESSION_SCRATCH_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompressionMetadata {
    pub codec: CheckpointCodec,
    pub chunk_bytes: u32,
    pub frame_count: u64,
    pub decoded_bytes: u64,
    pub encoded_checksum: String,
}

pub(crate) fn frames(payload_bytes: u64) -> u64 {
    payload_bytes.div_ceil(CHUNK_BYTES as u64)
}

pub(crate) fn encoded_bound(payload_bytes: u64) -> Result<u64, CodecError> {
    let full = payload_bytes / CHUNK_BYTES as u64;
    let tail = (payload_bytes % CHUNK_BYTES as u64) as usize;
    let full_frame = (zstd_safe::compress_bound(CHUNK_BYTES) + FRAME_PREFIX_BYTES) as u64;
    let tail_frame = if tail == 0 {
        0
    } else {
        (zstd_safe::compress_bound(tail) + FRAME_PREFIX_BYTES) as u64
    };
    full.checked_mul(full_frame)
        .and_then(|bytes| bytes.checked_add(tail_frame))
        .and_then(|bytes| bytes.checked_add(HEADER_BYTES as u64))
        .ok_or(CodecError::Invalid("encoded segment bound overflow"))
}

fn bounded_buffer(capacity: usize) -> Result<Vec<u8>, CodecError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(capacity)
        .map_err(|_| StoreError::Allocation)?;
    buffer.resize(capacity, 0);
    Ok(buffer)
}

fn codec_result(result: zstd_safe::SafeResult) -> Result<usize, CodecError> {
    result.map_err(|error| std::io::Error::other(zstd_safe::get_error_name(error)).into())
}

pub(crate) struct FrameEncoder {
    codec: CheckpointCodec,
    compressor: zstd_safe::CCtx<'static>,
    raw: Vec<u8>,
    encoded: Vec<u8>,
    used: usize,
    frame_count: u64,
    bytes: u64,
    hash: blake3::Hasher,
}

impl FrameEncoder {
    pub(crate) fn new(codec: CheckpointCodec, header: &[u8]) -> Result<Self, CodecError> {
        let mut compressor = zstd_safe::CCtx::try_create().ok_or(StoreError::Allocation)?;
        codec_result(compressor.set_parameter(CParameter::CompressionLevel(codec.level()?)))?;
        codec_result(compressor.set_parameter(CParameter::WindowLog(WINDOW_LOG)))?;
        codec_result(compressor.set_parameter(CParameter::ChecksumFlag(true)))?;
        codec_result(compressor.set_parameter(CParameter::ContentSizeFlag(true)))?;
        let mut hash = blake3::Hasher::new();
        hash.update(header);
        Ok(Self {
            codec,
            compressor,
            raw: bounded_buffer(CHUNK_BYTES)?,
            encoded: bounded_buffer(zstd_safe::compress_bound(CHUNK_BYTES))?,
            used: 0,
            frame_count: 0,
            bytes: header.len() as u64,
            hash,
        })
    }

    pub(crate) fn write(
        &mut self,
        writer: &mut impl Write,
        mut bytes: &[u8],
    ) -> Result<(), CodecError> {
        while !bytes.is_empty() {
            let count = bytes.len().min(CHUNK_BYTES - self.used);
            self.raw[self.used..self.used + count].copy_from_slice(&bytes[..count]);
            self.used += count;
            bytes = &bytes[count..];
            if self.used == CHUNK_BYTES {
                self.flush_frame(writer)?;
            }
        }
        Ok(())
    }

    fn flush_frame(&mut self, writer: &mut impl Write) -> Result<(), CodecError> {
        if self.used == 0 {
            return Ok(());
        }
        let count = codec_result(
            self.compressor
                .compress2(self.encoded.as_mut_slice(), &self.raw[..self.used]),
        )?;
        check(
            "compression scratch",
            self.raw.capacity() + self.encoded.capacity() + self.compressor.sizeof(),
            COMPRESSION_SCRATCH_BYTES,
        )?;
        let mut prefix = [0; FRAME_PREFIX_BYTES];
        prefix[..4].copy_from_slice(&(count as u32).to_le_bytes());
        prefix[4..].copy_from_slice(&(self.used as u32).to_le_bytes());
        writer.write_all(&prefix)?;
        writer.write_all(&self.encoded[..count])?;
        self.hash.update(&prefix);
        self.hash.update(&self.encoded[..count]);
        self.bytes = self
            .bytes
            .checked_add((prefix.len() + count) as u64)
            .ok_or(CodecError::Invalid("encoded segment extent overflow"))?;
        self.frame_count += 1;
        self.used = 0;
        Ok(())
    }

    pub(crate) fn finish(
        mut self,
        writer: &mut impl Write,
        decoded_bytes: u64,
    ) -> Result<(u64, CompressionMetadata), CodecError> {
        self.flush_frame(writer)?;
        Ok((
            self.bytes,
            CompressionMetadata {
                codec: self.codec,
                chunk_bytes: CHUNK_BYTES as u32,
                frame_count: self.frame_count,
                decoded_bytes,
                encoded_checksum: self.hash.finalize().to_hex().to_string(),
            },
        ))
    }
}

pub(crate) struct FrameDecoder {
    decompressor: zstd_safe::DCtx<'static>,
    raw: Vec<u8>,
    encoded: Vec<u8>,
    position: usize,
    end: usize,
    decoded_remaining: u64,
    encoded_remaining: u64,
    frames_remaining: u64,
    hash: blake3::Hasher,
}

impl FrameDecoder {
    pub(crate) fn new(
        metadata: &CompressionMetadata,
        header: &[u8],
        encoded_bytes: u64,
    ) -> Result<Self, CodecError> {
        let mut decompressor = zstd_safe::DCtx::try_create().ok_or(StoreError::Allocation)?;
        codec_result(decompressor.set_parameter(DParameter::WindowLogMax(WINDOW_LOG)))?;
        let mut hash = blake3::Hasher::new();
        hash.update(header);
        Ok(Self {
            decompressor,
            raw: bounded_buffer(CHUNK_BYTES)?,
            encoded: bounded_buffer(zstd_safe::compress_bound(CHUNK_BYTES))?,
            position: 0,
            end: 0,
            decoded_remaining: metadata
                .decoded_bytes
                .checked_sub(header.len() as u64)
                .ok_or(CodecError::Invalid("decoded segment extent"))?,
            encoded_remaining: encoded_bytes
                .checked_sub(header.len() as u64)
                .ok_or(CodecError::Invalid("encoded segment extent"))?,
            frames_remaining: metadata.frame_count,
            hash,
        })
    }

    pub(crate) fn read(
        &mut self,
        reader: &mut impl Read,
        mut output: &mut [u8],
    ) -> Result<(), CodecError> {
        while !output.is_empty() {
            if self.position == self.end {
                self.fill(reader)?;
            }
            let count = output.len().min(self.end - self.position);
            output[..count].copy_from_slice(&self.raw[self.position..self.position + count]);
            self.position += count;
            output = &mut output[count..];
        }
        Ok(())
    }

    fn fill(&mut self, reader: &mut impl Read) -> Result<(), CodecError> {
        if self.frames_remaining == 0 || self.decoded_remaining == 0 {
            return Err(CodecError::Invalid("compressed frame overread"));
        }
        let mut prefix = [0; FRAME_PREFIX_BYTES];
        self.encoded_remaining = self
            .encoded_remaining
            .checked_sub(prefix.len() as u64)
            .ok_or(CodecError::Invalid("compressed frame prefix extent"))?;
        reader.read_exact(&mut prefix)?;
        let encoded_count = u32::from_le_bytes(prefix[..4].try_into().unwrap()) as usize;
        let decoded_count = u32::from_le_bytes(prefix[4..].try_into().unwrap()) as usize;
        let expected = self.decoded_remaining.min(CHUNK_BYTES as u64) as usize;
        if decoded_count != expected
            || encoded_count == 0
            || encoded_count > zstd_safe::compress_bound(expected)
        {
            return Err(CodecError::Invalid("compressed frame lengths"));
        }
        self.encoded_remaining = self
            .encoded_remaining
            .checked_sub(encoded_count as u64)
            .ok_or(CodecError::Invalid("compressed frame extent"))?;
        let encoded_capacity = self.encoded.capacity();
        let bytes = &mut self.encoded[..encoded_count];
        reader.read_exact(bytes)?;
        validate_frame(bytes, expected)?;
        let actual = codec_result(
            self.decompressor
                .decompress(&mut self.raw[..expected], bytes),
        )?;
        check(
            "decompression scratch",
            self.raw.capacity() + encoded_capacity + self.decompressor.sizeof(),
            DECODER_SCRATCH_BYTES,
        )?;
        if actual != expected {
            return Err(CodecError::Invalid("decoded frame length"));
        }
        self.hash.update(&prefix);
        self.hash.update(bytes);
        self.decoded_remaining -= decoded_count as u64;
        self.frames_remaining -= 1;
        self.position = 0;
        self.end = expected;
        Ok(())
    }

    pub(crate) fn finish(self, metadata: &CompressionMetadata) -> Result<(), CodecError> {
        if self.frames_remaining != 0
            || self.decoded_remaining != 0
            || self.encoded_remaining != 0
            || self.position != self.end
            || self.hash.finalize().to_hex().as_str() != metadata.encoded_checksum
        {
            return Err(CodecError::Invalid("compressed extent or checksum"));
        }
        Ok(())
    }
}

fn validate_frame(bytes: &[u8], expected: usize) -> Result<(), CodecError> {
    // Bulk decoding does not itself enforce the streaming window limit. Check
    // the frame descriptor and explicit window before entering native code.
    if bytes.len() < 6 || bytes[..4] != ZSTD_MAGIC || bytes[4] & 0x04 == 0 {
        return Err(CodecError::Invalid(
            "Zstandard frame magic or checksum flag",
        ));
    }
    if bytes[4] & 0x20 == 0 {
        let descriptor = bytes[5];
        let log = u32::from(descriptor >> 3) + 10;
        let base = 1u64 << log;
        let window = base + (base / 8) * u64::from(descriptor & 7);
        if window > CHUNK_BYTES as u64 {
            return Err(CodecError::Invalid("Zstandard window exceeds chunk"));
        }
    }
    if zstd_safe::get_frame_content_size(bytes).ok().flatten() != Some(expected as u64)
        || zstd_safe::find_frame_compressed_size(bytes).ok() != Some(bytes.len())
    {
        return Err(CodecError::Invalid(
            "Zstandard frame extent or content size",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn encode(data: &[u8], codec: CheckpointCodec) -> (Vec<u8>, CompressionMetadata) {
        let header = [0; HEADER_BYTES];
        let mut output = Vec::new();
        let mut encoder = FrameEncoder::new(codec, &header).unwrap();
        for block in data.chunks(11003) {
            encoder.write(&mut output, block).unwrap();
        }
        let (bytes, metadata) = encoder
            .finish(&mut output, (header.len() + data.len()) as u64)
            .unwrap();
        assert_eq!(bytes as usize, header.len() + output.len());
        (output, metadata)
    }

    fn decode(encoded: &[u8], metadata: &CompressionMetadata) -> Result<Vec<u8>, CodecError> {
        let header = [0; HEADER_BYTES];
        let mut decoder =
            FrameDecoder::new(metadata, &header, (header.len() + encoded.len()) as u64)?;
        let mut input = Cursor::new(encoded);
        let mut decoded = vec![0; metadata.decoded_bytes as usize - header.len()];
        for bytes in decoded.chunks_mut(10151) {
            decoder.read(&mut input, bytes)?;
        }
        decoder.finish(metadata)?;
        Ok(decoded)
    }

    #[test]
    fn bounded_lossless_chunks() {
        let mut state = 0x1234_5678u64;
        let data: Vec<_> = (0..CHUNK_BYTES * 2 + 19)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        for codec in [CheckpointCodec::Zstd1, CheckpointCodec::Zstd3] {
            for raw in [&[][..], &data[..CHUNK_BYTES], &data[..]] {
                let (encoded, metadata) = encode(raw, codec);
                assert_eq!(metadata.frame_count, frames(raw.len() as u64));
                assert_eq!(decode(&encoded, &metadata).unwrap(), raw);
                assert_eq!(encode(raw, codec).0, encoded);
                assert!(
                    encoded.len() as u64 + HEADER_BYTES as u64
                        <= encoded_bound(raw.len() as u64).unwrap()
                );
            }
        }
    }

    #[test]
    fn malformed_frames_fail_closed() {
        let data = vec![5; CHUNK_BYTES + 1];
        let (encoded, metadata) = encode(&data, CheckpointCodec::Zstd1);
        let bad = |bytes: &[u8]| assert!(decode(bytes, &metadata).is_err());
        bad(&encoded[..encoded.len() - 1]);
        let mut trailing = encoded.clone();
        trailing.push(0);
        bad(&trailing);
        let mut oversized = encoded.clone();
        oversized[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        bad(&oversized);
        oversized = encoded.clone();
        oversized[4..8].copy_from_slice(&(CHUNK_BYTES as u32 + 1).to_le_bytes());
        bad(&oversized);
        let count = u32::from_le_bytes(encoded[..4].try_into().unwrap()) as usize;
        let first = &encoded[FRAME_PREFIX_BYTES..FRAME_PREFIX_BYTES + count];
        let mut concatenated = Vec::new();
        concatenated.extend_from_slice(&((count * 2) as u32).to_le_bytes());
        concatenated.extend_from_slice(&encoded[4..8]);
        concatenated.extend_from_slice(first);
        concatenated.extend_from_slice(first);
        concatenated.extend_from_slice(&encoded[FRAME_PREFIX_BYTES + count..]);
        bad(&concatenated);
        let mut corrupted = encoded.clone();
        corrupted[FRAME_PREFIX_BYTES + count - 1] ^= 1;
        bad(&corrupted);
        let mut window = first.to_vec();
        window[4] &= !0x20;
        window[5] = 0xff;
        assert!(validate_frame(&window, CHUNK_BYTES).is_err());
    }
}
