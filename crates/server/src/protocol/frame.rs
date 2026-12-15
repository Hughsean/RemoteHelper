use common::{
    Response,
    history_api::{HISTORY_FRAME_LIMIT, HistoryError, HistoryErrorCode, HistoryResponse},
};

const ENCRYPTION_TAG_LENGTH: usize = 16;

/// 常规路径只序列化一次，给 AES-GCM 认证标签留出空间。
pub fn encode_response(response: &Response) -> serde_json::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(response)?;
    if bytes.len() <= HISTORY_FRAME_LIMIT - ENCRYPTION_TAG_LENGTH {
        return Ok(bytes);
    }
    let error = match response {
        Response::History(_) => Response::History(HistoryResponse::Error(HistoryError {
            code: HistoryErrorCode::BudgetTooSmall,
            detail: "History response exceeds frame budget".into(),
        })),
        _ => Response::Error("Response exceeds frame budget".into()),
    };
    serde_json::to_vec(&error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::history_api::PacketPage;

    #[test]
    fn replaces_oversize_history_response_with_structured_error() {
        let message = Response::History(HistoryResponse::Blocks(PacketPage {
            bytes: "a".repeat(HISTORY_FRAME_LIMIT),
            offset: 0,
            next_offset: 4,
            through: 4,
            tail_cursor: None,
        }));
        let encoded = encode_response(&message).unwrap();
        assert!(encoded.len() + ENCRYPTION_TAG_LENGTH <= HISTORY_FRAME_LIMIT);
        assert!(matches!(serde_json::from_slice(&encoded).unwrap(),
            Response::History(HistoryResponse::Error(err)) if err.code == HistoryErrorCode::BudgetTooSmall));
    }
}
