use crate::state::AppState;
use common::{Response, ServiceAction, ServiceInfo};

pub(crate) async fn list_services(state: &AppState) -> Response {
    tracing::debug!("正在列出所有服务");
    let dynamic = state.dynamic_services.read().await;
    let mut processes = state.service_processes.write().await;
    processes.retain(|_, child| !matches!(child.try_wait(), Ok(Some(_))));
    let services = state
        .config
        .service
        .iter()
        .chain(dynamic.iter())
        .enumerate()
        .map(|(id, config)| {
            let process = processes.get(&id);
            ServiceInfo {
                id,
                description: config.description.clone(),
                running: process.is_some(),
                pid: process.and_then(tokio::process::Child::id),
            }
        })
        .collect();

    Response::Services(services)
}

pub(crate) async fn control_service(
    state: &AppState,
    id: usize,
    action: ServiceAction,
) -> Response {
    tracing::info!("服务控制请求 - ID: {}, 操作: {:?}", id, action);
    let services = &state.config.service;
    if let Some(config) = services.get(id) {
        if !config.allow_control {
            return Response::Error("此服务的远程控制已禁用".to_string());
        }
    } else if id - services.len() >= state.dynamic_services.read().await.len() {
        return Response::Error("服务 ID 超出范围".to_string());
    }

    let result = match action {
        ServiceAction::Start => crate::process::start_service(state, id).await,
        ServiceAction::Stop => crate::process::stop_service(state, id).await,
        ServiceAction::Restart => crate::process::restart_service(state, id).await,
    };
    match result {
        Ok(()) => Response::Ok,
        Err(e) => Response::Error(e.to_string()),
    }
}

pub(crate) async fn add_service(
    state: &AppState,
    description: String,
    exe_path: String,
    args: Vec<String>,
) -> Response {
    tracing::info!("正在添加新服务: {} (可执行文件: {})", description, exe_path);
    let mut dynamic = state.dynamic_services.write().await;
    dynamic.push(crate::config::ServiceConfig {
        description,
        exe_path,
        args,
        auto_start: crate::config::AutoStart::None,
        allow_control: true,
    });

    let id = state.config.service.len() + dynamic.len() - 1;
    Response::ServiceAdded(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listing_keeps_service_ids_and_drops_exited_processes() {
        let config = toml::from_str(
            r#"
            [server]
            local_port = 0
            [[service]]
            description = "static"
            exe_path = "unused"
            "#,
        )
        .unwrap();
        let state = AppState::new(
            config,
            crate::identity::ServerIdentity::for_test(),
            None,
            &[],
        );
        let added = add_service(&state, "dynamic".into(), "unused".into(), vec![]).await;
        assert!(matches!(added, Response::ServiceAdded(1)));

        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(child.wait().await.unwrap().success());
        state.service_processes.write().await.insert(1, child);

        let Response::Services(list) = list_services(&state).await else {
            panic!("expected service list");
        };
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].id, list[0].description.as_str()), (0, "static"));
        assert_eq!((list[1].id, list[1].description.as_str()), (1, "dynamic"));
        assert!(!list[1].running && list[1].pid.is_none());
        assert!(state.service_processes.read().await.is_empty());
        assert!(matches!(
            control_service(&state, 0, ServiceAction::Stop).await,
            Response::Error(_)
        ));
        assert!(matches!(
            control_service(&state, 1, ServiceAction::Stop).await,
            Response::Ok
        ));
        assert!(matches!(
            control_service(&state, 2, ServiceAction::Stop).await,
            Response::Error(_)
        ));
    }
}
