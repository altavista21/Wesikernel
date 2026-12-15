//! Fixed-width completion messages for isolated user-mode device drivers.
//!
//! Responses are carried over the existing bounded driver IPC endpoint. The
//! format is explicitly little-endian and does not depend on Rust struct layout.

pub const DRIVER_RESPONSE_SIZE: usize = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum DriverStatus {
    Success = 0,
    InvalidRequest = 1,
    PermissionDenied = 2,
    OutOfRange = 3,
    DeviceError = 4,
    Timeout = 5,
    Unsupported = 6,
    Cancelled = 7,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DriverResponse {
    pub status: DriverStatus,
    pub request_id: u64,
    pub transferred: u32,
    pub detail: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DriverResponseError {
    InvalidSize,
    UnsupportedVersion,
    InvalidStatus,
    InvalidReserved,
    InvalidRequestId,
    InvalidTransferCount,
}

impl DriverResponse {
    /// Encodes one completion into the fixed 24-byte little-endian wire format.
    pub fn encode(&self, output: &mut [u8]) -> Result<(), DriverResponseError> {
        if output.len() != DRIVER_RESPONSE_SIZE {
            return Err(DriverResponseError::InvalidSize);
        }
        if self.request_id == 0 {
            return Err(DriverResponseError::InvalidRequestId);
        }
        if self.transferred > crate::driver_protocol::MAX_DRIVER_TRANSFER
            || (self.status != DriverStatus::Success && self.transferred != 0)
        {
            return Err(DriverResponseError::InvalidTransferCount);
        }

        output[0..2]
            .copy_from_slice(&crate::driver_protocol::DRIVER_PROTOCOL_VERSION.to_le_bytes());
        output[2..4].copy_from_slice(&(self.status as u16).to_le_bytes());
        output[4..8].fill(0);
        output[8..16].copy_from_slice(&self.request_id.to_le_bytes());
        output[16..20].copy_from_slice(&self.transferred.to_le_bytes());
        output[20..24].copy_from_slice(&self.detail.to_le_bytes());
        Ok(())
    }

    /// Decodes and validates one completion without alignment assumptions.
    pub fn decode(input: &[u8]) -> Result<Self, DriverResponseError> {
        if input.len() != DRIVER_RESPONSE_SIZE {
            return Err(DriverResponseError::InvalidSize);
        }
        let version = u16::from_le_bytes([input[0], input[1]]);
        if version != crate::driver_protocol::DRIVER_PROTOCOL_VERSION {
            return Err(DriverResponseError::UnsupportedVersion);
        }
        if input[4..8] != [0; 4] {
            return Err(DriverResponseError::InvalidReserved);
        }

        let status = match u16::from_le_bytes([input[2], input[3]]) {
            0 => DriverStatus::Success,
            1 => DriverStatus::InvalidRequest,
            2 => DriverStatus::PermissionDenied,
            3 => DriverStatus::OutOfRange,
            4 => DriverStatus::DeviceError,
            5 => DriverStatus::Timeout,
            6 => DriverStatus::Unsupported,
            7 => DriverStatus::Cancelled,
            _ => return Err(DriverResponseError::InvalidStatus),
        };
        let request_id = u64::from_le_bytes(
            input[8..16]
                .try_into()
                .map_err(|_| DriverResponseError::InvalidSize)?,
        );
        let transferred = u32::from_le_bytes(
            input[16..20]
                .try_into()
                .map_err(|_| DriverResponseError::InvalidSize)?,
        );
        let detail = u32::from_le_bytes(
            input[20..24]
                .try_into()
                .map_err(|_| DriverResponseError::InvalidSize)?,
        );
        if request_id == 0 {
            return Err(DriverResponseError::InvalidRequestId);
        }
        if transferred > crate::driver_protocol::MAX_DRIVER_TRANSFER
            || (status != DriverStatus::Success && transferred != 0)
        {
            return Err(DriverResponseError::InvalidTransferCount);
        }

        Ok(Self {
            status,
            request_id,
            transferred,
            detail,
        })
    }
}

const _: () = {
    assert!(DRIVER_RESPONSE_SIZE <= crate::ipc::MAX_MESSAGE_SIZE);
};

/// Exercises round-trip encoding and rejects malformed completion messages.
pub fn self_check() -> Result<(), DriverResponseError> {
    let expected = DriverResponse {
        status: DriverStatus::Success,
        request_id: 0x1020_3040_5060_7080,
        transferred: 4096,
        detail: 0,
    };
    let mut bytes = [0_u8; DRIVER_RESPONSE_SIZE];
    expected.encode(&mut bytes)?;
    if DriverResponse::decode(&bytes)? != expected {
        return Err(DriverResponseError::InvalidSize);
    }

    let mut malformed = bytes;
    malformed[4] = 1;
    if DriverResponse::decode(&malformed) != Err(DriverResponseError::InvalidReserved) {
        return Err(DriverResponseError::InvalidReserved);
    }

    malformed = bytes;
    malformed[2..4].copy_from_slice(&u16::MAX.to_le_bytes());
    if DriverResponse::decode(&malformed) != Err(DriverResponseError::InvalidStatus) {
        return Err(DriverResponseError::InvalidStatus);
    }

    malformed = bytes;
    malformed[8..16].fill(0);
    if DriverResponse::decode(&malformed) != Err(DriverResponseError::InvalidRequestId) {
        return Err(DriverResponseError::InvalidRequestId);
    }

    malformed = bytes;
    malformed[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    if DriverResponse::decode(&malformed) != Err(DriverResponseError::InvalidTransferCount) {
        return Err(DriverResponseError::InvalidTransferCount);
    }
    Ok(())
}
