//! Allocation-free RFC 1951 DEFLATE and RFC 1950 zlib decoder.
//! Output is caller-owned and every copy is bounds-checked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InflateError {
    Truncated,
    InvalidHeader,
    InvalidBlockType,
    InvalidHuffmanTree,
    InvalidHuffmanCode,
    InvalidLength,
    InvalidDistance,
    OutputTooSmall,
    InvalidChecksum,
    PresetDictionaryUnsupported,
}

struct BitReader<'a> {
    input: &'a [u8],
    byte: usize,
    bit: u8,
}

impl<'a> BitReader<'a> {
    const fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            byte: 0,
            bit: 0,
        }
    }

    fn read_bits(&mut self, count: u8) -> Result<u32, InflateError> {
        if count > 24 {
            return Err(InflateError::InvalidHeader);
        }
        let mut value = 0u32;
        for shift in 0..count {
            let current = *self.input.get(self.byte).ok_or(InflateError::Truncated)?;
            value |= u32::from((current >> self.bit) & 1) << shift;
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.byte += 1;
            }
        }
        Ok(value)
    }

    fn align_byte(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.byte += 1;
        }
    }
}

struct Huffman {
    counts: [u16; 16],
    first_code: [u16; 16],
    first_symbol: [u16; 16],
    symbols: [u16; 288],
    max_bits: u8,
    symbol_count: usize,
}

impl Huffman {
    fn build(lengths: &[u8]) -> Result<Self, InflateError> {
        let mut tree = Self {
            counts: [0; 16],
            first_code: [0; 16],
            first_symbol: [0; 16],
            symbols: [0; 288],
            max_bits: 0,
            symbol_count: 0,
        };
        if lengths.is_empty() || lengths.len() > tree.symbols.len() {
            return Err(InflateError::InvalidHuffmanTree);
        }
        for length in lengths.iter().copied() {
            if length > 15 {
                return Err(InflateError::InvalidHuffmanTree);
            }
            if length != 0 {
                tree.counts[length as usize] += 1;
                tree.max_bits = tree.max_bits.max(length);
                tree.symbol_count += 1;
            }
        }
        if tree.symbol_count == 0 {
            return Err(InflateError::InvalidHuffmanTree);
        }

        let mut available = 1i32;
        for bits in 1..=15 {
            available = (available << 1) - i32::from(tree.counts[bits]);
            if available < 0 {
                return Err(InflateError::InvalidHuffmanTree);
            }
        }

        let mut code = 0u32;
        let mut symbol_offset = 0u16;
        for bits in 1..=15 {
            code = (code + u32::from(tree.counts[bits - 1])) << 1;
            if code > u32::from(u16::MAX) {
                return Err(InflateError::InvalidHuffmanTree);
            }
            tree.first_code[bits] = code as u16;
            tree.first_symbol[bits] = symbol_offset;
            symbol_offset += tree.counts[bits];
        }

        let mut cursor = 0usize;
        for bits in 1..=15 {
            for (symbol, length) in lengths.iter().copied().enumerate() {
                if length == bits as u8 {
                    tree.symbols[cursor] = symbol as u16;
                    cursor += 1;
                }
            }
        }
        Ok(tree)
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, InflateError> {
        let mut code = 0u16;
        for bits in 1..=self.max_bits {
            code = (code << 1) | reader.read_bits(1)? as u16;
            let first = self.first_code[bits as usize];
            let count = self.counts[bits as usize];
            if code >= first && code - first < count {
                let index = self.first_symbol[bits as usize] + (code - first);
                return self
                    .symbols
                    .get(index as usize)
                    .copied()
                    .ok_or(InflateError::InvalidHuffmanCode);
            }
        }
        Err(InflateError::InvalidHuffmanCode)
    }
}

const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];
const LENGTH_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DISTANCE_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Inflates a zlib-wrapped DEFLATE stream and verifies its Adler-32 checksum.
pub fn inflate_zlib(input: &[u8], output: &mut [u8]) -> Result<usize, InflateError> {
    if input.len() < 6 {
        return Err(InflateError::Truncated);
    }
    let cmf = input[0];
    let flg = input[1];
    if cmf & 0x0f != 8 || cmf >> 4 > 7 || (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
        return Err(InflateError::InvalidHeader);
    }
    if flg & 0x20 != 0 {
        return Err(InflateError::PresetDictionaryUnsupported);
    }
    let deflate_end = input.len() - 4;
    let written = inflate_raw(&input[2..deflate_end], output)?;
    let expected = u32::from_be_bytes([
        input[deflate_end],
        input[deflate_end + 1],
        input[deflate_end + 2],
        input[deflate_end + 3],
    ]);
    if adler32(&output[..written]) != expected {
        return Err(InflateError::InvalidChecksum);
    }
    Ok(written)
}

/// Inflates a raw DEFLATE stream.
pub fn inflate_raw(input: &[u8], output: &mut [u8]) -> Result<usize, InflateError> {
    let mut reader = BitReader::new(input);
    let mut written = 0usize;
    loop {
        let final_block = reader.read_bits(1)? != 0;
        let block_type = reader.read_bits(2)?;
        match block_type {
            0 => {
                reader.align_byte();
                let length = reader.read_bits(16)? as usize;
                let complement = reader.read_bits(16)? as u16;
                if (length as u16) != !complement {
                    return Err(InflateError::InvalidLength);
                }
                let end = written
                    .checked_add(length)
                    .ok_or(InflateError::OutputTooSmall)?;
                if end > output.len() {
                    return Err(InflateError::OutputTooSmall);
                }
                for byte in &mut output[written..end] {
                    *byte = reader.read_bits(8)? as u8;
                }
                written = end;
            }
            1 => {
                let (literal, distance) = fixed_trees()?;
                inflate_codes(&mut reader, &literal, &distance, output, &mut written)?;
            }
            2 => {
                let (literal, distance) = dynamic_trees(&mut reader)?;
                inflate_codes(&mut reader, &literal, &distance, output, &mut written)?;
            }
            _ => return Err(InflateError::InvalidBlockType),
        }
        if final_block {
            break;
        }
    }
    Ok(written)
}

fn fixed_trees() -> Result<(Huffman, Huffman), InflateError> {
    let mut literal_lengths = [0u8; 288];
    literal_lengths[..144].fill(8);
    literal_lengths[144..256].fill(9);
    literal_lengths[256..280].fill(7);
    literal_lengths[280..].fill(8);
    let distance_lengths = [5u8; 32];
    Ok((
        Huffman::build(&literal_lengths)?,
        Huffman::build(&distance_lengths)?,
    ))
}

fn dynamic_trees(reader: &mut BitReader<'_>) -> Result<(Huffman, Huffman), InflateError> {
    let literal_count = reader.read_bits(5)? as usize + 257;
    let distance_count = reader.read_bits(5)? as usize + 1;
    let code_count = reader.read_bits(4)? as usize + 4;
    if literal_count > 286 || distance_count > 32 {
        return Err(InflateError::InvalidHuffmanTree);
    }

    let mut code_lengths = [0u8; 19];
    for index in 0..code_count {
        code_lengths[CODE_LENGTH_ORDER[index]] = reader.read_bits(3)? as u8;
    }
    let code_tree = Huffman::build(&code_lengths)?;
    let total = literal_count + distance_count;
    let mut lengths = [0u8; 318];
    let mut index = 0usize;
    while index < total {
        match code_tree.decode(reader)? {
            value @ 0..=15 => {
                lengths[index] = value as u8;
                index += 1;
            }
            16 => {
                if index == 0 {
                    return Err(InflateError::InvalidHuffmanTree);
                }
                let repeat = reader.read_bits(2)? as usize + 3;
                if index + repeat > total {
                    return Err(InflateError::InvalidHuffmanTree);
                }
                let previous_length = lengths[index - 1];
                lengths[index..index + repeat].fill(previous_length);
                index += repeat;
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if index + repeat > total {
                    return Err(InflateError::InvalidHuffmanTree);
                }
                lengths[index..index + repeat].fill(0);
                index += repeat;
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if index + repeat > total {
                    return Err(InflateError::InvalidHuffmanTree);
                }
                lengths[index..index + repeat].fill(0);
                index += repeat;
            }
            _ => return Err(InflateError::InvalidHuffmanCode),
        }
    }
    let literal = Huffman::build(&lengths[..literal_count])?;
    let distance = Huffman::build(&lengths[literal_count..total])?;
    Ok((literal, distance))
}

fn inflate_codes(
    reader: &mut BitReader<'_>,
    literal: &Huffman,
    distance: &Huffman,
    output: &mut [u8],
    written: &mut usize,
) -> Result<(), InflateError> {
    loop {
        match literal.decode(reader)? {
            symbol @ 0..=255 => {
                if *written >= output.len() {
                    return Err(InflateError::OutputTooSmall);
                }
                output[*written] = symbol as u8;
                *written += 1;
            }
            256 => return Ok(()),
            symbol @ 257..=285 => {
                let length_index = symbol as usize - 257;
                let length = LENGTH_BASE[length_index]
                    + reader.read_bits(LENGTH_EXTRA[length_index])? as usize;
                let distance_symbol = distance.decode(reader)? as usize;
                if distance_symbol >= DISTANCE_BASE.len() {
                    return Err(InflateError::InvalidDistance);
                }
                let distance_value = DISTANCE_BASE[distance_symbol]
                    + reader.read_bits(DISTANCE_EXTRA[distance_symbol])? as usize;
                if distance_value == 0 || distance_value > *written {
                    return Err(InflateError::InvalidDistance);
                }
                let end = written
                    .checked_add(length)
                    .ok_or(InflateError::OutputTooSmall)?;
                if end > output.len() {
                    return Err(InflateError::OutputTooSmall);
                }
                for index in *written..end {
                    output[index] = output[index - distance_value];
                }
                *written = end;
            }
            _ => return Err(InflateError::InvalidHuffmanCode),
        }
    }
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in bytes.chunks(5_552) {
        for byte in chunk {
            a += u32::from(*byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inflates_zlib_hello_world() {
        let compressed = [
            0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00, 0x06, 0x2c, 0x02, 0x15,
        ];
        let mut output = [0u8; 32];
        let length = inflate_zlib(&compressed, &mut output).unwrap();
        assert_eq!(&output[..length], b"hello");
    }

    #[test]
    fn rejects_invalid_checksum_and_small_output() {
        let compressed = [
            0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00, 0x06, 0x2c, 0x02, 0x14,
        ];
        let mut output = [0u8; 32];
        assert_eq!(
            inflate_zlib(&compressed, &mut output),
            Err(InflateError::InvalidChecksum)
        );
        assert_eq!(
            inflate_zlib(
                &[
                    0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00, 0x06, 0x2c, 0x02, 0x15
                ],
                &mut [0u8; 2]
            ),
            Err(InflateError::OutputTooSmall)
        );
    }
}
