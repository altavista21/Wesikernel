//! Fixed-memory office document and spreadsheet core for SawitOS.
//! This module is kernel-resident and does not allocate or depend on std.

pub const DOCUMENT_CAPACITY: usize = 16 * 1024;
pub const SHEET_ROWS: usize = 12;
pub const SHEET_COLUMNS: usize = 6;
pub const CELL_CAPACITY: usize = 48;
pub const CSV_CAPACITY: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OfficeError {
    Full,
    InvalidPosition,
    InvalidCell,
    InvalidCsv,
    UnsupportedFormula,
    DivisionByZero,
}

pub struct Document {
    bytes: [u8; DOCUMENT_CAPACITY],
    length: usize,
    cursor: usize,
    dirty: bool,
}

impl Document {
    pub const fn new() -> Self {
        Self {
            bytes: [0; DOCUMENT_CAPACITY],
            length: 0,
            cursor: 0,
            dirty: false,
        }
    }

    pub fn load(&mut self, input: &[u8]) -> Result<(), OfficeError> {
        if input.len() > DOCUMENT_CAPACITY {
            return Err(OfficeError::Full);
        }
        self.bytes[..input.len()].copy_from_slice(input);
        self.bytes[input.len()..self.length].fill(0);
        self.length = input.len();
        self.cursor = self.cursor.min(self.length);
        self.dirty = false;
        Ok(())
    }

    pub fn insert(&mut self, byte: u8) -> Result<(), OfficeError> {
        if self.length == DOCUMENT_CAPACITY {
            return Err(OfficeError::Full);
        }
        if self.cursor > self.length {
            return Err(OfficeError::InvalidPosition);
        }
        self.bytes
            .copy_within(self.cursor..self.length, self.cursor + 1);
        self.bytes[self.cursor] = byte;
        self.cursor += 1;
        self.length += 1;
        self.dirty = true;
        Ok(())
    }

    pub fn insert_bytes(&mut self, input: &[u8]) -> Result<(), OfficeError> {
        if input.len() > DOCUMENT_CAPACITY - self.length {
            return Err(OfficeError::Full);
        }
        for byte in input {
            self.insert(*byte)?;
        }
        Ok(())
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 || self.cursor > self.length {
            return false;
        }
        self.cursor -= 1;
        self.bytes
            .copy_within(self.cursor + 1..self.length, self.cursor);
        self.length -= 1;
        self.bytes[self.length] = 0;
        self.dirty = true;
        true
    }

    pub fn delete(&mut self) -> bool {
        if self.cursor >= self.length {
            return false;
        }
        self.bytes
            .copy_within(self.cursor + 1..self.length, self.cursor);
        self.length -= 1;
        self.bytes[self.length] = 0;
        self.dirty = true;
        true
    }

    pub fn move_cursor(&mut self, position: usize) -> Result<(), OfficeError> {
        if position > self.length {
            return Err(OfficeError::InvalidPosition);
        }
        self.cursor = position;
        Ok(())
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }
    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.length);
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    pub fn len(&self) -> usize {
        self.length
    }
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
pub struct Cell {
    bytes: [u8; CELL_CAPACITY],
    length: u8,
}

impl Cell {
    const EMPTY: Self = Self {
        bytes: [0; CELL_CAPACITY],
        length: 0,
    };
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length as usize]
    }
    pub fn set(&mut self, value: &[u8]) -> Result<(), OfficeError> {
        if value.len() > CELL_CAPACITY {
            return Err(OfficeError::Full);
        }
        self.bytes.fill(0);
        self.bytes[..value.len()].copy_from_slice(value);
        self.length = value.len() as u8;
        Ok(())
    }
}

pub struct Spreadsheet {
    cells: [[Cell; SHEET_COLUMNS]; SHEET_ROWS],
    dirty: bool,
}

impl Spreadsheet {
    pub const fn new() -> Self {
        Self {
            cells: [[Cell::EMPTY; SHEET_COLUMNS]; SHEET_ROWS],
            dirty: false,
        }
    }

    pub fn set(&mut self, row: usize, column: usize, value: &[u8]) -> Result<(), OfficeError> {
        if row >= SHEET_ROWS || column >= SHEET_COLUMNS {
            return Err(OfficeError::InvalidCell);
        }
        self.cells[row][column].set(value)?;
        self.dirty = true;
        Ok(())
    }

    pub fn get(&self, row: usize, column: usize) -> Result<&[u8], OfficeError> {
        if row >= SHEET_ROWS || column >= SHEET_COLUMNS {
            return Err(OfficeError::InvalidCell);
        }
        Ok(self.cells[row][column].as_bytes())
    }

    pub fn evaluate(&self, row: usize, column: usize) -> Result<i64, OfficeError> {
        let value = self.get(row, column)?;
        if value.first() != Some(&b'=') {
            return parse_integer(value);
        }
        evaluate_expression(&value[1..])
    }

    pub fn load_csv(&mut self, input: &[u8]) -> Result<(), OfficeError> {
        let mut row = 0usize;
        let mut column = 0usize;
        let mut start = 0usize;
        for index in 0..=input.len() {
            if index == input.len()
                || input[index] == b','
                || input[index] == b'\n'
                || input[index] == b'\r'
            {
                if row >= SHEET_ROWS || column >= SHEET_COLUMNS {
                    return Err(OfficeError::InvalidCsv);
                }
                self.set(row, column, &input[start..index])?;
                if index < input.len() && input[index] == b'\n' {
                    row += 1;
                    column = 0;
                } else if index < input.len() && input[index] == b',' {
                    column += 1;
                }
                start = index + 1;
            }
        }
        Ok(())
    }

    pub fn write_csv(&self, output: &mut [u8]) -> Result<usize, OfficeError> {
        let mut used = 0usize;
        for row in 0..SHEET_ROWS {
            let mut last = SHEET_COLUMNS;
            while last > 0 && self.cells[row][last - 1].length == 0 {
                last -= 1;
            }
            if last == 0 {
                if row == 0 {
                    continue;
                }
                break;
            }
            for column in 0..last {
                if column != 0 {
                    push_byte(output, &mut used, b',')?;
                }
                let value = self.cells[row][column].as_bytes();
                let quoted = value
                    .iter()
                    .any(|byte| matches!(*byte, b',' | b'"' | b'\n' | b'\r'));
                if quoted {
                    push_byte(output, &mut used, b'"')?;
                }
                for byte in value {
                    if *byte == b'"' {
                        push_byte(output, &mut used, b'"')?;
                    }
                    push_byte(output, &mut used, *byte)?;
                }
                if quoted {
                    push_byte(output, &mut used, b'"')?;
                }
            }
            push_byte(output, &mut used, b'\n')?;
        }
        Ok(used)
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }
}

impl Default for Spreadsheet {
    fn default() -> Self {
        Self::new()
    }
}

fn push_byte(output: &mut [u8], used: &mut usize, byte: u8) -> Result<(), OfficeError> {
    if *used >= output.len() {
        return Err(OfficeError::Full);
    }
    output[*used] = byte;
    *used += 1;
    Ok(())
}

fn parse_integer(input: &[u8]) -> Result<i64, OfficeError> {
    if input.is_empty() {
        return Ok(0);
    }
    let mut index = 0usize;
    let negative = input[0] == b'-';
    if input[0] == b'-' || input[0] == b'+' {
        index = 1;
    }
    if index == input.len() {
        return Err(OfficeError::UnsupportedFormula);
    }
    let mut value = 0i64;
    while index < input.len() {
        let byte = input[index];
        if !byte.is_ascii_digit() {
            return Err(OfficeError::UnsupportedFormula);
        }
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(i64::from(byte - b'0')))
            .ok_or(OfficeError::UnsupportedFormula)?;
        index += 1;
    }
    Ok(if negative { -value } else { value })
}

fn evaluate_expression(input: &[u8]) -> Result<i64, OfficeError> {
    let operator = input
        .iter()
        .position(|byte| matches!(*byte, b'+' | b'-' | b'*' | b'/'));
    let Some(index) = operator else {
        return parse_integer(input);
    };
    let left = parse_integer(&input[..index])?;
    let right = parse_integer(&input[index + 1..])?;
    match input[index] {
        b'+' => left
            .checked_add(right)
            .ok_or(OfficeError::UnsupportedFormula),
        b'-' => left
            .checked_sub(right)
            .ok_or(OfficeError::UnsupportedFormula),
        b'*' => left
            .checked_mul(right)
            .ok_or(OfficeError::UnsupportedFormula),
        b'/' if right == 0 => Err(OfficeError::DivisionByZero),
        b'/' => left
            .checked_div(right)
            .ok_or(OfficeError::UnsupportedFormula),
        _ => Err(OfficeError::UnsupportedFormula),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_edits_without_heap_allocation() {
        let mut document = Document::new();
        document.insert_bytes(b"Surat").unwrap();
        document.move_left();
        document.insert(b'!').unwrap();
        assert_eq!(document.bytes(), b"Sura!t");
        assert!(document.backspace());
        assert_eq!(document.bytes(), b"Surat");
        assert!(document.is_dirty());
    }

    #[test]
    fn spreadsheet_csv_and_basic_formulas() {
        let mut sheet = Spreadsheet::new();
        sheet.load_csv(b"Nama,Jumlah\nSawit,12\n").unwrap();
        sheet.set(2, 1, b"=12*3").unwrap();
        assert_eq!(sheet.evaluate(2, 1), Ok(36));
        let mut output = [0u8; CSV_CAPACITY];
        let length = sheet.write_csv(&mut output).unwrap();
        assert!(output[..length].windows(5).any(|part| part == b"Sawit"));
    }

    #[test]
    fn csv_writer_quotes_fields_and_escapes_embedded_quotes() {
        let mut sheet = Spreadsheet::new();
        sheet.set(0, 0, b"Nama, Unit").unwrap();
        sheet.set(0, 1, b"Dia \"Sawit\"").unwrap();
        let mut output = [0u8; CSV_CAPACITY];
        let length = sheet.write_csv(&mut output).unwrap();
        assert_eq!(&output[..length], b"\"Nama, Unit\",\"Dia \"\"Sawit\"\"\"\n");
    }

    #[test]
    fn spreadsheet_rejects_bad_coordinates_and_division_by_zero() {
        let mut sheet = Spreadsheet::new();
        assert_eq!(
            sheet.set(SHEET_ROWS, 0, b"x"),
            Err(OfficeError::InvalidCell)
        );
        sheet.set(0, 0, b"=8/0").unwrap();
        assert_eq!(sheet.evaluate(0, 0), Err(OfficeError::DivisionByZero));
    }
}
