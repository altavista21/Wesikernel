use crate::capability::CapabilityRights;

pub const DRIVER_PROTOCOL_VERSION: u16 = 1;
pub const DRIVER_REQUEST_SIZE: usize = 40;
pub const MAX_DRIVER_TRANSFER: u32 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum DriverOperation {
    Read = 1,
    Write = 2,
    Flush = 3,
    Reset = 4,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DriverRequest {
    pub version: u16,
    pub operation: u16,
    pub flags: u32,
    pub capability: u64,
    pub request_id: u64,
    pub buffer_address: u64,
    pub buffer_length: u32,
    pub reserved: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DriverProtocolError {
    InvalidSize,
    UnsupportedVersion,
    UnsupportedOperation,
    InvalidFlags,
    InvalidCapability,
    InvalidRequestId,
    InvalidBuffer,
    TransferTooLarge,
}

impl DriverRequest {
    /// Decodes the fixed-width little-endian IPC request without alignment assumptions.
    pub fn decode(bytes: &[u8]) -> Result<Self, DriverProtocolError> {
        if bytes.len() != DRIVER_REQUEST_SIZE {
            return Err(DriverProtocolError::InvalidSize);
        }
        let request = Self {
            version: u16::from_le_bytes([bytes[0], bytes[1]]),
            operation: u16::from_le_bytes([bytes[2], bytes[3]]),
            flags: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            capability: u64::from_le_bytes(
                bytes[8..16]
                    .try_into()
                    .map_err(|_| DriverProtocolError::InvalidSize)?,
            ),
            request_id: u64::from_le_bytes(
                bytes[16..24]
                    .try_into()
                    .map_err(|_| DriverProtocolError::InvalidSize)?,
            ),
            buffer_address: u64::from_le_bytes(
                bytes[24..32]
                    .try_into()
                    .map_err(|_| DriverProtocolError::InvalidSize)?,
            ),
            buffer_length: u32::from_le_bytes(
                bytes[32..36]
                    .try_into()
                    .map_err(|_| DriverProtocolError::InvalidSize)?,
            ),
            reserved: u32::from_le_bytes(
                bytes[36..40]
                    .try_into()
                    .map_err(|_| DriverProtocolError::InvalidSize)?,
            ),
        };
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<DriverOperation, DriverProtocolError> {
        if self.version != DRIVER_PROTOCOL_VERSION {
            return Err(DriverProtocolError::UnsupportedVersion);
        }
        if self.flags != 0 || self.reserved != 0 {
            return Err(DriverProtocolError::InvalidFlags);
        }
        if crate::capability::CapabilityHandle::from_raw(self.capability).is_none() {
            return Err(DriverProtocolError::InvalidCapability);
        }
        if self.request_id == 0 {
            return Err(DriverProtocolError::InvalidRequestId);
        }
        let operation = match self.operation {
            1 => DriverOperation::Read,
            2 => DriverOperation::Write,
            3 => DriverOperation::Flush,
            4 => DriverOperation::Reset,
            _ => return Err(DriverProtocolError::UnsupportedOperation),
        };
        match operation {
            DriverOperation::Read | DriverOperation::Write => {
                if self.buffer_length == 0 {
                    return Err(DriverProtocolError::InvalidBuffer);
                }
                if self.buffer_length > MAX_DRIVER_TRANSFER {
                    return Err(DriverProtocolError::TransferTooLarge);
                }
                if self.buffer_address < 4096
                    || self
                        .buffer_address
                        .checked_add(u64::from(self.buffer_length))
                        .is_none()
                {
                    return Err(DriverProtocolError::InvalidBuffer);
                }
            }
            DriverOperation::Flush | DriverOperation::Reset => {
                if self.buffer_address != 0 || self.buffer_length != 0 {
                    return Err(DriverProtocolError::InvalidBuffer);
                }
            }
        }
        Ok(operation)
    }

    pub const fn required_rights(operation: DriverOperation) -> CapabilityRights {
        match operation {
            DriverOperation::Read => CapabilityRights::READ,
            DriverOperation::Write => CapabilityRights::WRITE,
            DriverOperation::Flush | DriverOperation::Reset => CapabilityRights::CONTROL,
        }
    }
}

const _: () = {
    assert!(core::mem::size_of::<DriverRequest>() == DRIVER_REQUEST_SIZE);
};
