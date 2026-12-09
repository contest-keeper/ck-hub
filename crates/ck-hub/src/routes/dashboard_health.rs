use serde::Serialize;
use time::OffsetDateTime;

use super::{
    Arc, CACHE_CONTROL, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, denied,
    require_in, unavailable,
};
use crate::inbox::{QueueCounts, QueueProbe};
use crate::metrics::Hour;
use crate::store::StoreError;

#[derive(Serialize)]
struct Health {
    // Platform-wide counters span every tenant, so only the operator's admins get them.
    #[serde(flatten)]
    hub_wide: Option<HubWide>,
    sticks: Vec<StickHealth>,
    judges: Vec<JudgeHealth>,
}

#[derive(Serialize)]
struct HubWide {
    version: &'static str,
    uptime_seconds: u64,
    queueing: bool,
    queue_counts: Option<QueueCounts>,
    last_hour: Hour,
}

#[derive(Serialize)]
struct StickHealth {
    stick_id: String,
    team: String,
    #[serde(with = "time::serde::rfc3339::option")]
    last_heartbeat: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    last_upload: Option<OffsetDateTime>,
}

#[derive(Serialize)]
struct JudgeHealth {
    contest: String,
    judge: &'static str,
    round_id: u64,
    #[serde(with = "time::serde::rfc3339::option")]
    last_success: Option<OffsetDateTime>,
    lag_seconds: Option<i64>,
}

fn read(hub: &Hub, organization: &str, operator: bool) -> Result<Health, StoreError> {
    let now = (hub.clock)();
    let mut sticks = Vec::new();
    for stick in hub.stick_entries(organization)? {
        sticks.push(StickHealth {
            team: stick.team,
            last_heartbeat: hub
                .store
                .last_heartbeat(organization, &stick.stick_id)?
                .map(|report| report.received_at),
            last_upload: hub
                .store
                .last_recording_upload(organization, &stick.stick_id)?,
            stick_id: stick.stick_id.to_string(),
        });
    }
    let mut judges = Vec::new();
    for contest in hub.contests(organization)? {
        for round in contest.rounds {
            let last_success = hub
                .store
                .participants_read(organization, round.judge, round.round_id)?
                .and_then(|read| read.last_success());
            judges.push(JudgeHealth {
                contest: contest.name.clone(),
                judge: round.judge.label(),
                round_id: round.round_id,
                last_success,
                lag_seconds: last_success.map(|at| (now - at).whole_seconds().max(0)),
            });
        }
    }
    Ok(Health {
        hub_wide: operator.then(|| HubWide {
            version: crate::VERSION,
            uptime_seconds: hub.metrics.uptime_seconds(),
            queueing: hub.queue_probe.is_some(),
            queue_counts: hub.queue_probe.as_ref().and_then(QueueProbe::counts),
            last_hour: hub.metrics.last_hour(),
        }),
        sticks,
        judges,
    })
}

pub(super) async fn health(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let operator = access.role.allows(Role::Admin);
    match tokio::task::spawn_blocking(move || {
        let operator = operator && hub.is_operator(&access.organization.id);
        read(&hub, &access.organization.id, operator)
    })
    .await
    {
        Ok(Ok(health)) => ([(CACHE_CONTROL, "no-store")], Json(health)).into_response(),
        Ok(Err(error)) => {
            tracing::warn!("the health dashboard could not read organisation data: {error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
