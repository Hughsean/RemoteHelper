use windows_sys::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

/// SMBIOS 基板（Type 2）信息。
#[derive(Debug, Clone)]
pub struct SmbiosInfo {
    pub manufacturer: String,
    pub product: String,
    pub version: Option<String>,
    pub serial: Option<String>,
}

/// 从 Windows 提供的原始 SMBIOS 表中读取基板信息。
pub fn get_baseboard_info() -> Option<SmbiosInfo> {
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if size == 0 {
        tracing::warn!("GetSystemFirmwareTable returned size 0 for RSMB");
        return None;
    }

    let mut data = vec![0; size as usize];
    let written = unsafe { GetSystemFirmwareTable(RSMB, 0, data.as_mut_ptr(), size) };
    if written == 0 {
        tracing::warn!("GetSystemFirmwareTable failed to retrieve data");
        return None;
    }
    parse_baseboard(data.get(..written as usize)?)
}

fn parse_baseboard(raw: &[u8]) -> Option<SmbiosInfo> {
    // RawSMBIOSData starts with four version/method bytes and a DWORD table length.
    let (header, records) = raw.split_at_checked(8)?;
    let length = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
    let mut table = records.get(..length)?;

    while table.len() >= 4 {
        let kind = table[0];
        let len = usize::from(table[1]);
        if kind == 127 || len < 4 {
            break;
        }

        let (fields, rest) = table.split_at_checked(len)?;
        // A double NUL closes each record's string set, including an empty one.
        let end = rest.windows(2).position(|pair| pair == [0, 0])?;
        if kind == 2 {
            let get = |offset: usize| {
                let index = fields.get(offset)?.checked_sub(1)?;
                let bytes = rest[..end].split(|b| *b == 0).nth(index as usize)?;
                let text = std::str::from_utf8(bytes).ok()?.trim();
                (!text.is_empty()).then(|| text.to_owned())
            };
            let manufacturer = get(4).unwrap_or_default();
            let product = get(5).unwrap_or_default();
            if !manufacturer.is_empty() || !product.is_empty() {
                return Some(SmbiosInfo {
                    manufacturer,
                    product,
                    version: get(6),
                    serial: get(7),
                });
            }
        }
        table = &rest[end + 2..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_table(records: &[u8]) -> Vec<u8> {
        let mut raw = vec![0, 3, 6, 0];
        raw.extend_from_slice(&(records.len() as u32).to_le_bytes());
        raw.extend_from_slice(records);
        raw
    }

    #[test]
    fn finds_baseboard_after_bios_record() {
        let raw =
            raw_table(b"\x00\x04\0\0BIOS\0\0\x02\x08\x01\0\x01\x02\0\x03 Example \0Model\0ID\0\0");
        let board = parse_baseboard(&raw).unwrap();
        assert_eq!(board.manufacturer, "Example");
        assert_eq!(board.product, "Model");
        assert_eq!(board.version, None);
        assert_eq!(board.serial.as_deref(), Some("ID"));
    }

    #[test]
    fn ignores_truncated_tables_and_unterminated_strings() {
        let mut raw = raw_table(b"\x02\x06\0\0\x01\x02Vendor\0Model\0");
        assert!(parse_baseboard(&raw).is_none());
        raw.pop();
        assert!(parse_baseboard(&raw).is_none());
        assert!(parse_baseboard(&raw[..7]).is_none());
    }
}
