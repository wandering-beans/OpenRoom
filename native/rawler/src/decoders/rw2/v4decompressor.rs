use crate::{bits::LEu16, decoders::*, decompressors::decompress_strips_fn, pumps::BitPump};

pub(crate) fn decode_panasonic_v4(buf: &[u8], width: usize, height: usize, split: bool, dummy: bool) -> PixU16 {
  decompress_strips_fn(
    width,
    height,
    5,
    dummy,
    &(|out: &mut [u16], _strip, row| {
      let skip = ((width * row * 9) + (width / 14 * 2 * row)) / 8;
      let blocks = skip / 0x4000;
      let src = &buf[blocks * 0x4000..];
      let mut pump = BitPumpPanasonic::new(src, split);
      for _ in 0..(skip % 0x4000) {
        pump.get_bits(8);
      }

      let mut sh: i32 = 0;
      for out in out.chunks_exact_mut(14) {
        let mut pred: [i32; 2] = [0, 0];
        let mut nonz: [i32; 2] = [0, 0];

        for i in 0..14 {
          if (i % 3) == 2 {
            sh = 4 >> (3 - pump.get_bits(2));
          }
          if nonz[i & 1] != 0 {
            let j = pump.get_bits(8) as i32;
            if j != 0 {
              pred[i & 1] -= 0x80 << sh;
              if pred[i & 1] < 0 || sh == 4 {
                pred[i & 1] &= !(-1 << sh);
              }
              pred[i & 1] += j << sh;
            }
          } else {
            nonz[i & 1] = pump.get_bits(8) as i32;
            if nonz[i & 1] != 0 || i > 11 {
              pred[i & 1] = (nonz[i & 1] << 4) | (pump.get_bits(4) as i32);
            }
          }
          out[i] = pred[i & 1] as u16;
        }
      }
      Ok(())
    }),
  )
  .expect("Failed to decode") // Decoder should never fail
}

pub struct BitPumpPanasonic<'a> {
  buffer: &'a [u8],
  pos: usize,
  nbits: u32,
  split: bool,
}

impl<'a> BitPumpPanasonic<'a> {
  pub fn new(src: &'a [u8], split: bool) -> BitPumpPanasonic<'a> {
    BitPumpPanasonic {
      buffer: src,
      pos: 0,
      nbits: 0,
      split,
    }
  }
}

impl<'a> BitPump for BitPumpPanasonic<'a> {
  fn peek_bits(&mut self, num: u32) -> u32 {
    if num > self.nbits {
      self.nbits += 0x4000 * 8;
      self.pos += 0x4000;
    }
    let mut byte = ((self.nbits - num) >> 3) ^ 0x3ff0;
    if self.split {
      byte = (byte + 0x4000 - 0x2008) % 0x4000;
    }
    // A split block is rotated. A sample spanning the last byte continues
    // at the start of this block, even if another block follows it.
    let base = self.pos - 0x4000;
    let bits = if byte == 0x3fff {
      u16::from_le_bytes([self.buffer[base + 0x3fff], self.buffer[base]])
    } else {
      LEu16(self.buffer, base + byte as usize)
    } as u32;
    (bits >> ((self.nbits - num) & 7)) & (0x0ffffffffu32 >> (32 - num))
  }

  fn consume_bits(&mut self, num: u32) {
    self.nbits -= num;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn split_sample_wraps_inside_its_own_block() {
    let mut input = [0_u8; 0x4001];
    input[0] = 0x0d;
    input[0x3fff] = 0xe0;
    input[0x4000] = 0x05; // The next block must not affect this sample.
    let mut pump = BitPumpPanasonic::new(&input, true);
    pump.get_bits(4);
    pump.consume_bits(0x2007 * 8);
    assert_eq!(pump.get_bits(8), 0xde);
  }
}
