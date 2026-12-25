pub const MAGIC: [u8; 4] = *b"NV01";
pub const HEADER_SIZE: usize = 24;

pub const PACKET_AUDIO: u8 = 1;
pub const PACKET_PING: u8 = 2;
pub const PACKET_PONG: u8 = 3;
pub const PACKET_STOP: u8 = 4;

pub const FLAG_SILENCE: u8 = 1 << 0;
pub const FLAG_STEREO: u8 = 1 << 1;

pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;
pub const DEFAULT_CHANNELS: u8 = 2;
pub const DEFAULT_DISCOVERY_PORT: u16 = 19820;
pub const DEFAULT_AUDIO_PORT: u16 = 19821;
pub const MULTICAST_IPV4: [u8; 4] = [239, 255, 77, 88];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub pkt_type: u8,
    pub flags: u8,
    pub channels: u8,
    pub sample_bits: u8,
    pub seq: u32,
    pub timestamp: u32,
    pub sample_rate: u32,
    pub sender_hash: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct PongPayload {
    pub echo_time_ns: u64,
    pub buffer_ms: f32,
    pub lost_packets: u32,
    pub active: bool,
}

/// FNV-1a 32-bit hash for compact sender identification in UDP headers.
pub fn hash_device_id(id: &str) -> u32 {
    let mut hash: u32 = 0x811c9dc5;
    for b in id.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(0x01000193);
    }
    hash
}

pub fn encode_header(dst: &mut [u8], h: &PacketHeader) {
    dst[0..4].copy_from_slice(&MAGIC);
    dst[4] = h.pkt_type;
    dst[5] = h.flags;
    dst[6] = h.channels;
    dst[7] = h.sample_bits;
    dst[8..12].copy_from_slice(&h.seq.to_be_bytes());
    dst[12..16].copy_from_slice(&h.timestamp.to_be_bytes());
    dst[16..20].copy_from_slice(&h.sample_rate.to_be_bytes());
    dst[20..24].copy_from_slice(&h.sender_hash.to_be_bytes());
}

pub fn decode_header(src: &[u8]) -> Option<PacketHeader> {
    if src.len() < HEADER_SIZE || src[0..4] != MAGIC {
        return None;
    }
    Some(PacketHeader {
        pkt_type: src[4],
        flags: src[5],
        channels: src[6],
        sample_bits: src[7],
        seq: u32::from_be_bytes(src[8..12].try_into().ok()?),
        timestamp: u32::from_be_bytes(src[12..16].try_into().ok()?),
        sample_rate: u32::from_be_bytes(src[16..20].try_into().ok()?),
        sender_hash: u32::from_be_bytes(src[20..24].try_into().ok()?),
    })
}

/// Encode interleaved float32 samples into signed 16-bit little-endian PCM with soft limiting.
pub fn encode_f32_to_i16_le(samples: &[f32], dst: &mut [u8]) -> usize {
    let count = samples.len().min(dst.len() / 2);
    for (i, &sample) in samples.iter().take(count).enumerate() {
        let s = if sample.abs() > 0.98 {
            sample.tanh()
        } else {
            sample
        }
        .clamp(-1.0, 1.0);
        let q = (s * 32767.0).round() as i16;
        let bytes = q.to_le_bytes();
        dst[i * 2] = bytes[0];
        dst[i * 2 + 1] = bytes[1];
    }
    count * 2
}

/// Decode signed 16-bit little-endian PCM into interleaved float32 samples.
pub fn decode_i16_le_to_f32(src: &[u8], dst: &mut Vec<f32>) {
    let count = src.len() / 2;
    dst.clear();
    dst.reserve(count);
    const INV: f32 = 1.0 / 32768.0;
    for chunk in src.chunks_exact(2) {
        let v = i16::from_le_bytes([chunk[0], chunk[1]]);
        dst.push(v as f32 * INV);
    }
}

pub fn encode_ping(dst: &mut [u8], sender_hash: u32, seq: u32, send_time_ns: u64) -> usize {
    let header = PacketHeader {
        pkt_type: PACKET_PING,
        flags: 0,
        channels: DEFAULT_CHANNELS,
        sample_bits: 16,
        seq,
        timestamp: 0,
        sample_rate: DEFAULT_SAMPLE_RATE,
        sender_hash,
    };
    encode_header(dst, &header);
    dst[HEADER_SIZE..HEADER_SIZE + 8].copy_from_slice(&send_time_ns.to_be_bytes());
    HEADER_SIZE + 8
}

pub fn decode_ping(src: &[u8]) -> Option<u64> {
    if src.len() < HEADER_SIZE + 8 {
        return None;
    }
    Some(u64::from_be_bytes(
        src[HEADER_SIZE..HEADER_SIZE + 8].try_into().ok()?,
    ))
}

pub fn encode_pong(dst: &mut [u8], sender_hash: u32, seq: u32, payload: PongPayload) -> usize {
    let header = PacketHeader {
        pkt_type: PACKET_PONG,
        flags: 0,
        channels: DEFAULT_CHANNELS,
        sample_bits: 16,
        seq,
        timestamp: 0,
        sample_rate: DEFAULT_SAMPLE_RATE,
        sender_hash,
    };
    encode_header(dst, &header);
    dst[HEADER_SIZE..HEADER_SIZE + 8].copy_from_slice(&payload.echo_time_ns.to_be_bytes());
    let buf_x10 = (payload.buffer_ms.max(0.0) * 10.0).round() as u32;
    dst[HEADER_SIZE + 8..HEADER_SIZE + 12].copy_from_slice(&buf_x10.to_be_bytes());
    dst[HEADER_SIZE + 12..HEADER_SIZE + 16].copy_from_slice(&payload.lost_packets.to_be_bytes());
    let active: u32 = if payload.active { 1 } else { 0 };
    dst[HEADER_SIZE + 16..HEADER_SIZE + 20].copy_from_slice(&active.to_be_bytes());
    HEADER_SIZE + 20
}

pub fn decode_pong(src: &[u8]) -> Option<PongPayload> {
    if src.len() < HEADER_SIZE + 20 {
        return None;
    }
    Some(PongPayload {
        echo_time_ns: u64::from_be_bytes(src[HEADER_SIZE..HEADER_SIZE + 8].try_into().ok()?),
        buffer_ms: u32::from_be_bytes(src[HEADER_SIZE + 8..HEADER_SIZE + 12].try_into().ok()?)
            as f32
            / 10.0,
        lost_packets: u32::from_be_bytes(src[HEADER_SIZE + 12..HEADER_SIZE + 16].try_into().ok()?),
        active: u32::from_be_bytes(src[HEADER_SIZE + 16..HEADER_SIZE + 20].try_into().ok()?) != 0,
    })
}

pub fn encode_stop(dst: &mut [u8], sender_hash: u32) -> usize {
    let header = PacketHeader {
        pkt_type: PACKET_STOP,
        flags: 0,
        channels: DEFAULT_CHANNELS,
        sample_bits: 16,
        seq: 0,
        timestamp: 0,
        sample_rate: DEFAULT_SAMPLE_RATE,
        sender_hash,
    };
    encode_header(dst, &header);
    HEADER_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_pcm_roundtrip() {
        let h = PacketHeader {
            pkt_type: PACKET_AUDIO,
            flags: FLAG_STEREO,
            channels: 2,
            sample_bits: 16,
            seq: 42,
            timestamp: 9600,
            sample_rate: 48000,
            sender_hash: hash_device_id("device-abc"),
        };
        let mut buf = [0u8; HEADER_SIZE + 16];
        encode_header(&mut buf, &h);
        let decoded = decode_header(&buf).unwrap();
        assert_eq!(decoded, h);

        let input = [0.0f32, 0.5, -0.5, 0.99, -1.0];
        let mut pcm = [0u8; 10];
        let written = encode_f32_to_i16_le(&input, &mut pcm);
        assert_eq!(written, 10);
        let mut out = Vec::new();
        decode_i16_le_to_f32(&pcm, &mut out);
        assert_eq!(out.len(), 5);
        assert!((out[1] - 0.5).abs() < 0.001);
        assert!((out[2] + 0.5).abs() < 0.001);
    }

    #[test]
    fn ping_pong_roundtrip() {
        let mut buf = [0u8; 64];
        let n = encode_ping(&mut buf, 1234, 9, 987654321);
        assert_eq!(decode_ping(&buf[..n]), Some(987654321));

        let n2 = encode_pong(
            &mut buf,
            1234,
            9,
            PongPayload {
                echo_time_ns: 987654321,
                buffer_ms: 12.4,
                lost_packets: 3,
                active: true,
            },
        );
        let pong = decode_pong(&buf[..n2]).unwrap();
        assert_eq!(pong.echo_time_ns, 987654321);
        assert!((pong.buffer_ms - 12.4).abs() < 0.05);
        assert_eq!(pong.lost_packets, 3);
        assert!(pong.active);
    }
}
