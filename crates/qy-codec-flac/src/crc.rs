//! FLAC 帧头 CRC-8 与帧 CRC-16（RFC 9639 §9.1.8、§9.3）。
//!
//! CRC-8：多项式 x^8 + x^2 + x + 1（0x07），初值 0，不反射；
//! CRC-16：多项式 x^16 + x^15 + x^2 + 1（0x8005），初值 0，不反射。

const fn table8() -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u8;
        let mut k = 0;
        while k < 8 {
            c = if c & 0x80 != 0 {
                (c << 1) ^ 0x07
            } else {
                c << 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

const fn table16() -> [u16; 256] {
    let mut t = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u16) << 8;
        let mut k = 0;
        while k < 8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x8005
            } else {
                c << 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static T8: [u8; 256] = table8();
static T16: [u16; 256] = table16();

#[inline]
fn step8(c: u8, b: &u8) -> u8 {
    T8[usize::from(c ^ b)]
}

#[inline]
fn step16(c: u16, b: &u8) -> u16 {
    (c << 8) ^ T16[usize::from((c >> 8) as u8 ^ b)]
}

pub fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, step8)
}

pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, step16)
}

/// M2 T5：Kani 有界证明（`cargo kani -Z stubbing -p qy-codec-flac --harness crc`）。查表实现与按位的参考定义
/// （逐位移位、最高位为 1 时异或多项式）对任意长度 ≤ 4 的输入相等。
#[cfg(kani)]
mod proofs {
    use super::*;

    fn crc8_bitwise(mut c: u8, data: &[u8]) -> u8 {
        for &b in data {
            c ^= b;
            for _ in 0..8 {
                c = if c & 0x80 != 0 {
                    (c << 1) ^ 0x07
                } else {
                    c << 1
                };
            }
        }
        c
    }

    fn crc16_bitwise(mut c: u16, data: &[u8]) -> u16 {
        for &b in data {
            c ^= u16::from(b) << 8;
            for _ in 0..8 {
                c = if c & 0x8000 != 0 {
                    (c << 1) ^ 0x8005
                } else {
                    c << 1
                };
            }
        }
        c
    }

    // FV-05：空串为基例。任意相等前缀状态追加任意字节后仍相等。
    #[kani::proof]
    #[kani::unwind(10)]
    fn crc16_induction_step() {
        assert!(crc16(&[]) == crc16_bitwise(0, &[]));
        let c: u16 = kani::any();
        let b: u8 = kani::any();
        assert!(step16(c, &b) == crc16_bitwise(c, &[b]));
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn crc8_induction_step() {
        assert!(crc8(&[]) == crc8_bitwise(0, &[]));
        let c: u8 = kani::any();
        let b: u8 = kani::any();
        assert!(step8(c, &b) == crc8_bitwise(c, &[b]));
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn crc8_matches_bitwise_reference() {
        let data: [u8; 4] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= data.len());
        assert!(crc8(&data[..len]) == crc8_bitwise(0, &data[..len]));
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn crc16_matches_bitwise_reference() {
        let data: [u8; 4] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= data.len());
        assert!(crc16(&data[..len]) == crc16_bitwise(0, &data[..len]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        // CRC-8/SMBUS 与 CRC-16/BUYPASS(UMTS) 的标准校验值（"123456789"）。
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
        assert_eq!(crc8(&[]), 0);
        assert_eq!(crc16(&[]), 0);
    }
}
