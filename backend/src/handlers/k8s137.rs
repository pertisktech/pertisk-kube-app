//! Dynamic lists for Kubernetes 1.37 APIs that are not in the pinned OpenAPI types.
//! Each kind tries stable versions first and falls back to earlier versions.

use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use kube::{
    api::{ApiResource, DeleteParams, DynamicObject, GroupVersionKind, ListParams},
    Api,
};
use serde::Serialize;
use tracing::warn;

use crate::AppState;

struct FeatureApi {
    kind: &'static str,
    group: &'static str,
    versions: &'static [&'static str],
    plural: &'static str,
    namespaced: bool,
}

fn feature_api(kind: &str) -> Option<FeatureApi> {
    Some(match kind {
        "resourceclaims" => FeatureApi {
            kind: "ResourceClaim",
            group: "resource.k8s.io",
            versions: &["v1", "v1beta2", "v1beta1", "v1alpha3"],
            plural: "resourceclaims",
            namespaced: true,
        },
        "resourceclaimtemplates" => FeatureApi {
            kind: "ResourceClaimTemplate",
            group: "resource.k8s.io",
            versions: &["v1", "v1beta2", "v1beta1", "v1alpha3"],
            plural: "resourceclaimtemplates",
            namespaced: true,
        },
        "deviceclasses" => FeatureApi {
            kind: "DeviceClass",
            group: "resource.k8s.io",
            versions: &["v1", "v1beta2", "v1beta1", "v1alpha3"],
            plural: "deviceclasses",
            namespaced: false,
        },
        "devicetaintrules" => FeatureApi {
            kind: "DeviceTaintRule",
            group: "resource.k8s.io",
            versions: &["v1", "v1beta2", "v1beta1", "v1alpha3"],
            plural: "devicetaintrules",
            namespaced: false,
        },
        "podgroups" => FeatureApi {
            kind: "PodGroup",
            group: "scheduling.k8s.io",
            versions: &["v1beta1", "v1alpha2", "v1alpha1"],
            plural: "podgroups",
            namespaced: true,
        },
        "schedulingworkloads" => FeatureApi {
            kind: "Workload",
            group: "scheduling.k8s.io",
            versions: &["v1beta1", "v1alpha2", "v1alpha1"],
            plural: "workloads",
            namespaced: true,
        },
        "storageversionmigrations" => FeatureApi {
            kind: "StorageVersionMigration",
            group: "storagemigration.k8s.io",
            versions: &["v1", "v1beta1", "v1alpha1"],
            plural: "storageversionmigrations",
            namespaced: false,
        },
        _ => return None,
    })
}

fn is_missing_api(err: &kube::Error) -> bool {
    match err {
        kube::Error::Api(api_err) => api_err.code == 404 || api_err.code == 403,
        other => {
            let text = other.to_string().to_lowercase();
            text.contains("404") || text.contains("not found") || text.contains("forbidden")
        }
    }
}

async fn resolve_api(client: kube::Client, spec: &FeatureApi) -> Option<(Api<DynamicObject>, String)> {
    for version in spec.versions {
        let resource = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk(spec.group, version, spec.kind),
            spec.plural,
        );
        let api: Api<DynamicObject> = Api::all_with(client.clone(), &resource);
        match api.list(&ListParams::default().limit(1)).await {
            Ok(_) => {
                return Some((
                    Api::all_with(client, &resource),
                    format!("{}/{}", spec.group, version),
                ));
            }
            Err(err) if is_missing_api(&err) => continue,
            Err(err) => {
                warn!(kind = spec.kind, version, error = %err, "Kubernetes 1.37 API probe failed");
                return None;
            }
        }
    }
    None
}

fn scoped_api(client: kube::Client, spec: &FeatureApi, version: &str, namespace: &str) -> Api<DynamicObject> {
    let api_version = version
        .split_once('/')
        .map(|(_, version)| version)
        .unwrap_or(version);
    let resource = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(spec.group, api_version, spec.kind),
        spec.plural,
    );
    if spec.namespaced && !namespace.is_empty() && namespace != "-" {
        Api::namespaced_with(client, namespace, &resource)
    } else {
        Api::all_with(client, &resource)
    }
}

fn summarize(kind: &str, data: &serde_json::Value) -> String {
    let spec = data.get("spec").cloned().unwrap_or(serde_json::Value::Null);
    let status = data.get("status").cloned().unwrap_or(serde_json::Value::Null);
    let conditions = status
        .get("conditions")
        .and_then(|value| value.as_array())
        .map(|conditions| {
            conditions
                .iter()
                .filter_map(|condition| {
                    let type_name = condition.get("type")?.as_str()?;
                    let state = condition.get("status")?.as_str()?;
                    Some(format!("{type_name}={state}"))
                })
                .take(3)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|value| !value.is_empty());

    let specific = match kind {
        "resourceclaims" => status
            .pointer("/allocation/devices")
            .or_else(|| status.get("devices"))
            .and_then(|value| value.as_array())
            .map(|devices| format!("{} device{}", devices.len(), if devices.len() == 1 { "" } else { "s" })),
        "podgroups" | "schedulingworkloads" => status
            .get("phase")
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .or_else(|| spec.get("minCount").and_then(|value| value.as_i64()).map(|count| format!("min {count}"))),
        "storageversionmigrations" => spec
            .pointer("/resource/resource")
            .or_else(|| spec.pointer("/resource/group"))
            .and_then(|value| value.as_str())
            .map(str::to_string),
        "deviceclasses" => spec
            .get("selectors")
            .and_then(|value| value.as_array())
            .map(|selectors| format!("{} selector{}", selectors.len(), if selectors.len() == 1 { "" } else { "s" })),
        "devicetaintrules" => spec
            .pointer("/taint/key")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        _ => None,
    };

    specific.or(conditions).unwrap_or_else(|| "-".into())
}

fn status_text(data: &serde_json::Value) -> String {
    let status = data.get("status");
    status
        .and_then(|value| value.get("phase"))
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .or_else(|| {
            status
                .and_then(|value| value.get("conditions"))
                .and_then(|value| value.as_array())
                .and_then(|conditions| conditions.first())
                .and_then(|condition| {
                    let type_name = condition.get("type")?.as_str()?;
                    let state = condition.get("status")?.as_str()?;
                    Some(format!("{type_name}: {state}"))
                })
        })
        .unwrap_or_else(|| "-".into())
}

#[derive(Serialize)]
pub struct K8s137Item {
    pub name: String,
    pub namespace: String,
    pub api_version: String,
    pub status: String,
    pub summary: String,
    pub age: String,
}

#[derive(Serialize)]
pub struct K8s137ListResponse {
    pub data: Vec<K8s137Item>,
    pub total: usize,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
}

pub(crate) async fn open_k8s137_all(client: kube::Client, kind: &str) -> Option<Api<DynamicObject>> {
    let spec = feature_api(kind)?;
    resolve_api(client, &spec).await.map(|(api, _)| api)
}

pub async fn list_k8s137(
    Path(kind): Path<String>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let Some(spec) = feature_api(&kind) else {
        return (
            StatusCode::NOT_FOUND,
            Json(K8s137ListResponse {
                data: Vec::new(),
                total: 0,
                available: false,
                api_version: None,
            }),
        )
            .into_response();
    };

    let client = state.kube_client().await;
    let Some((api, api_version)) = resolve_api(client, &spec).await else {
        return (
            StatusCode::OK,
            Json(K8s137ListResponse {
                data: Vec::new(),
                total: 0,
                available: false,
                api_version: None,
            }),
        )
            .into_response();
    };

    match api.list(&ListParams::default()).await {
        Ok(list) => {
            let items = list
                .items
                .into_iter()
                .map(|item| {
                    let value = serde_json::to_value(&item).unwrap_or_default();
                    let name = item.metadata.name.clone().unwrap_or_default();
                    let namespace = item.metadata.namespace.clone().unwrap_or_else(|| "-".into());
                    let age = item
                        .metadata
                        .creation_timestamp
                        .as_ref()
                        .map(|time| time.0.to_rfc3339())
                        .unwrap_or_default();
                    K8s137Item {
                        name,
                        namespace,
                        api_version: api_version.clone(),
                        status: status_text(&value),
                        summary: summarize(&kind, &value),
                        age,
                    }
                })
                .collect::<Vec<_>>();
            let total = items.len();
            (
                StatusCode::OK,
                Json(K8s137ListResponse {
                    data: items,
                    total,
                    available: true,
                    api_version: Some(api_version),
                }),
            )
                .into_response()
        }
        Err(err) => {
            warn!(kind, error = %err, "Failed to list Kubernetes 1.37 resource");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub async fn get_k8s137_yaml(
    Path((kind, namespace, name)): Path<(String, String, String)>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let Some(spec) = feature_api(&kind) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let client = state.kube_client().await;
    let Some((_, api_version)) = resolve_api(client.clone(), &spec).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let api = scoped_api(client, &spec, &api_version, &namespace);
    match api.get(&name).await {
        Ok(object) => match serde_yaml::to_string(&object) {
            Ok(yaml) => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
                yaml,
            )
                .into_response(),
            Err(err) => {
                warn!(kind, namespace, name, error = %err, "Failed to serialize Kubernetes 1.37 YAML");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        },
        Err(err) => {
            warn!(kind, namespace, name, error = %err, "Failed to get Kubernetes 1.37 object");
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

pub async fn delete_k8s137(
    Path((kind, namespace, name)): Path<(String, String, String)>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let Some(spec) = feature_api(&kind) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let client = state.kube_client().await;
    let Some((_, api_version)) = resolve_api(client.clone(), &spec).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let api = scoped_api(client, &spec, &api_version, &namespace);
    match api.delete(&name, &DeleteParams::default()).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => {
            warn!(kind, namespace, name, error = %err, "Failed to delete Kubernetes 1.37 object");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
