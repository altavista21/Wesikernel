//! CMOS RTC reader for calendar time used by certificate validity checks.
//!
//! RTC values are hardware-local time. Callers MUST supply the configured
//! local UTC offset before using unix_seconds_utc; this module never assumes
//! that the machine RTC is already set to UTC.

use core::arch::asm;

const CMOS_INDEX: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;
const REG_SECONDS: u8 = 0x00;
const REG_MINUTES: u8 = 0x02;
const REG_HOURS: u8 = 0x04;
const REG_DAY: u8 = 0x07;
const REG_MONTH: u8 = 0x08;
const REG_YEAR: u8 = 0x09;
const REG_STATUS_A: u8 = 0x0a;
const REG_STATUS_B: u8 = 0x0b;
const REG_CENTURY: u8 = 0x32;
const UIP: u8 = 0x80;
const READ_RETRIES: usize = 100_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RtcError {
    UnstableRead,
    InvalidBcd,
    InvalidDate,
    InvalidTime,
    InvalidUtcOffset,
    TimestampOverflow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RtcDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[inline]
unsafe fn read_register(register: u8) -> u8 {
    let previous_index: u8;
    // SAFETY: Read the current selector so the NMI-enable bit can be preserved.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") CMOS_INDEX,
            out("al") previous_index,
            options(nomem, nostack, preserves_flags)
        );
    }
    let selected = (previous_index & 0x80) | (register & 0x7f);
    // SAFETY: Selects the requested CMOS register without changing NMI state.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") CMOS_INDEX,
            in("al") selected,
            options(nomem, nostack, preserves_flags)
        );
    }
    let value: u8;
    // SAFETY: Reads the selected CMOS data register.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") CMOS_DATA,
            out("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    // SAFETY: Restore the prior CMOS selector and its NMI-enable state.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") CMOS_INDEX,
            in("al") previous_index,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

fn decode_bcd(value: u8) -> Result<u8, RtcError> {
    let low = value & 0x0f;
    let high = value >> 4;
    if low > 9 || high > 9 {
        return Err(RtcError::InvalidBcd);
    }
    Ok(high * 10 + low)
}

fn decode_value(value: u8, binary_mode: bool) -> Result<u8, RtcError> {
    if binary_mode {
        Ok(value)
    } else {
        decode_bcd(value)
    }
}

fn is_leap_year(year: u16) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: u16, month: u8) -> Option<u8> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap_year(year) { 29 } else { 28 }),
        _ => None,
    }
}

impl RtcDateTime {
    pub fn validate(self) -> Result<Self, RtcError> {
        let maximum_day = days_in_month(self.year, self.month).ok_or(RtcError::InvalidDate)?;
        if self.year < 1970 || self.day == 0 || self.day > maximum_day {
            return Err(RtcError::InvalidDate);
        }
        if self.hour > 23 || self.minute > 59 || self.second > 59 {
            return Err(RtcError::InvalidTime);
        }
        Ok(self)
    }

    /// Converts local RTC time to Unix seconds using an explicit UTC offset.
    /// Offset is local time minus UTC (WIB = 420 minutes).
    pub fn unix_seconds_utc(self, utc_offset_minutes: i16) -> Result<u64, RtcError> {
        if !(-840..=840).contains(&utc_offset_minutes) {
            return Err(RtcError::InvalidUtcOffset);
        }
        let value = self.validate()?;
        let mut days: i64 = 0;
        for year in 1970..value.year {
            days += if is_leap_year(year) { 366 } else { 365 };
        }
        for month in 1..value.month {
            days += i64::from(days_in_month(value.year, month).ok_or(RtcError::InvalidDate)?);
        }
        days += i64::from(value.day - 1);
        let local_seconds = days
            .checked_mul(86_400)
            .and_then(|v| v.checked_add(i64::from(value.hour) * 3_600))
            .and_then(|v| v.checked_add(i64::from(value.minute) * 60))
            .and_then(|v| v.checked_add(i64::from(value.second)))
            .ok_or(RtcError::TimestampOverflow)?;
        let utc_seconds = local_seconds
            .checked_sub(i64::from(utc_offset_minutes) * 60)
            .ok_or(RtcError::TimestampOverflow)?;
        u64::try_from(utc_seconds).map_err(|_| RtcError::TimestampOverflow)
    }
}

/// Reads a stable CMOS RTC snapshot. The century register is used when valid;
/// otherwise years 70..99 map to 19xx and 00..69 to 20xx.
pub fn read_datetime() -> Result<RtcDateTime, RtcError> {
    for _ in 0..READ_RETRIES {
        // SAFETY: CMOS register access uses fixed hardware ports.
        if unsafe { read_register(REG_STATUS_A) } & UIP != 0 {
            core::hint::spin_loop();
            continue;
        }

        let second_a = unsafe { read_register(REG_SECONDS) };
        let minute = unsafe { read_register(REG_MINUTES) };
        let hour = unsafe { read_register(REG_HOURS) };
        let day = unsafe { read_register(REG_DAY) };
        let month = unsafe { read_register(REG_MONTH) };
        let year = unsafe { read_register(REG_YEAR) };
        let century = unsafe { read_register(REG_CENTURY) };
        let status_b = unsafe { read_register(REG_STATUS_B) };
        let second_b = unsafe { read_register(REG_SECONDS) };
        if second_a != second_b || unsafe { read_register(REG_STATUS_A) } & UIP != 0 {
            continue;
        }

        let binary_mode = status_b & 0x04 != 0;
        let hour_24 = status_b & 0x02 != 0;
        let pm = hour & 0x80 != 0;
        let raw_hour = hour & 0x7f;
        let mut hour_value = decode_value(raw_hour, binary_mode)?;
        if !hour_24 {
            if hour_value == 0 || hour_value > 12 {
                return Err(RtcError::InvalidTime);
            }
            hour_value %= 12;
            if pm {
                hour_value += 12;
            }
        }

        let year_value = decode_value(year, binary_mode)?;
        let century_value = match decode_value(century, binary_mode) {
            Ok(value) if value == 19 || value == 20 => value,
            _ if year_value >= 70 => 19,
            _ => 20,
        };
        let full_year = u16::from(century_value) * 100 + u16::from(year_value);
        return RtcDateTime {
            year: full_year,
            month: decode_value(month, binary_mode)?,
            day: decode_value(day, binary_mode)?,
            hour: hour_value,
            minute: decode_value(minute, binary_mode)?,
            second: decode_value(second_a, binary_mode)?,
        }
        .validate();
    }
    Err(RtcError::UnstableRead)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_wib_to_utc() {
        let local = RtcDateTime {
            year: 2026,
            month: 12,
            day: 16,
            hour: 10,
            minute: 0,
            second: 0,
        };
        assert_eq!(local.unix_seconds_utc(420).unwrap(), 1_797_396_000);
    }

    #[test]
    fn rejects_invalid_calendar_date() {
        let invalid = RtcDateTime {
            year: 2025,
            month: 2,
            day: 29,
            hour: 12,
            minute: 0,
            second: 0,
        };
        assert_eq!(invalid.validate(), Err(RtcError::InvalidDate));
    }
}
