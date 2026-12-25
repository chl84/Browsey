//! High-level network URI connect flow used by the frontend.

use crate::errors::api_error::ApiResult;
use serde::Serialize;

#[cfg(target_os = "windows")]
use super::error::{NetworkError, NetworkErrorCode};
#[cfg(not(target_os = "windows"))]
use super::mounts;
use super::{
    discovery,
    error::{map_api_result, NetworkResult},
    uri::{self, NetworkUriKind},
};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConnectNetworkUriResult {
    pub kind: NetworkUriKind,
    pub normalized_uri: Option<String>,
    pub mounted_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
pub async fn connect_network_uri(
    uri: String,
    app: tauri::AppHandle,
) -> ApiResult<ConnectNetworkUriResult> {
    map_api_result(connect_network_uri_impl(uri, app).await)
}

#[cfg(not(target_os = "windows"))]
async fn connect_network_uri_impl(
    uri: String,
    app: tauri::AppHandle,
) -> NetworkResult<ConnectNetworkUriResult> {
    let classified = uri::classify_uri(&uri);
    let kind = classified.kind;
    let normalized_uri = classified
        .normalized_uri
        .clone()
        .or_else(|| Some(uri.trim().to_string()));

    match kind {
        NetworkUriKind::NotUri | NetworkUriKind::Unsupported => Ok(ConnectNetworkUriResult {
            kind,
            normalized_uri: classified.normalized_uri,
            mounted_path: None,
            warning: None,
        }),
        NetworkUriKind::External => {
            let target = normalized_uri.unwrap_or_default();
            discovery::open_network_uri_impl(target).await?;
            Ok(ConnectNetworkUriResult {
                kind,
                normalized_uri: classified.normalized_uri,
                mounted_path: None,
                warning: None,
            })
        }
        NetworkUriKind::Mountable => {
            let target = normalized_uri.unwrap_or_default();
            #[cfg(target_os = "linux")]
            if classified.scheme.as_deref() == Some("mtp") {
                let mounted_path = mounts::mount_mtp_uri_impl(target, app).await?;
                return Ok(ConnectNetworkUriResult {
                    kind,
                    normalized_uri: classified.normalized_uri,
                    mounted_path: Some(mounted_path),
                    warning: None,
                });
            }
            #[cfg(target_os = "linux")]
            {
                let mounted = mounts::mount_network_uri_impl(target, app).await?;
                Ok(ConnectNetworkUriResult {
                    kind,
                    normalized_uri: Some(mounted.uri),
                    mounted_path: Some(mounted.path),
                    warning: mounted.warning,
                })
            }
            #[cfg(not(target_os = "linux"))]
            {
                mounts::mount_partition_impl(target.clone(), app).await?;
                let mounts = mounts::list_mounts_sync()?;
                let mounted_path = uri::resolve_mounted_path_for_uri_in_mounts(&target, &mounts);
                Ok(ConnectNetworkUriResult {
                    kind,
                    normalized_uri: classified.normalized_uri,
                    mounted_path,
                    warning: None,
                })
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[tauri::command]
pub async fn connect_network_uri(uri: String) -> ApiResult<ConnectNetworkUriResult> {
    map_api_result(connect_network_uri_impl(uri).await)
}

#[cfg(target_os = "windows")]
async fn connect_network_uri_impl(uri: String) -> NetworkResult<ConnectNetworkUriResult> {
    let classified = uri::classify_uri(&uri);
    let kind = classified.kind;
    let normalized_uri = classified
        .normalized_uri
        .clone()
        .or_else(|| Some(uri.trim().to_string()));

    match kind {
        NetworkUriKind::NotUri | NetworkUriKind::Unsupported => Ok(ConnectNetworkUriResult {
            kind,
            normalized_uri: classified.normalized_uri,
            mounted_path: None,
            warning: None,
        }),
        NetworkUriKind::External => {
            let target = normalized_uri.unwrap_or_default();
            discovery::open_network_uri_impl(target).await?;
            Ok(ConnectNetworkUriResult {
                kind,
                normalized_uri: classified.normalized_uri,
                mounted_path: None,
                warning: None,
            })
        }
        NetworkUriKind::Mountable => Err(NetworkError::new(
            NetworkErrorCode::UnsupportedUri,
            "Network mounts are not supported on Windows yet",
        )),
    }
}
