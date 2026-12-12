//! The profile checksum: the STM32 hardware CRC-32.

/// CRC-32 as the STM32 CRC unit computes it: polynomial `0x04C11DB7`, initial value
/// `0xFFFFFFFF`, no reflection, no final XOR, data fed as 32-bit little-endian words.
///
/// Returns `None` if the length is not a multiple of 4 (the firmware only checksums whole words).
pub fn stm32_crc(data: &[u8]) -> Option<u32> {
    if !data.len().is_multiple_of(4) {
        return None;
    }
    let mut crc: u32 = 0xFFFF_FFFF;
    let (words, _) = data.as_chunks::<4>();
    for word in words {
        crc ^= u32::from_le_bytes(*word);
        for _ in 0..32 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    Some(crc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_initial_value() {
        assert_eq!(stm32_crc(&[]), Some(0xFFFF_FFFF));
    }

    #[test]
    fn rejects_partial_words() {
        assert_eq!(stm32_crc(&[1, 2, 3]), None);
    }

    #[test]
    fn known_vector() {
        // STM32 reference value for the single word 0x12345678 (from memory; the real ground truth
        // is that all five slot dumps in fixtures/local verify, see tests/fixtures.rs).
        assert_eq!(stm32_crc(&0x1234_5678u32.to_le_bytes()), Some(0xDF8A_8A2B));
    }
}
