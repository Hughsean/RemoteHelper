use crate::state::AppState;
use common::Response;

pub(crate) async fn get_status(state: &AppState) -> Response {
    match state.monitor.snapshot().await {
        Some(snapshot) => Response::Status((*snapshot).clone()),
        None => Response::Error("SampleNotReady: 采样尚未就绪，请重试".into()),
    }
}
