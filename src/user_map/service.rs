use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::{
    AdminChecker, DayView, Directory, Error, EventKind, EventView, Member, MemberActivity,
    MemberView, Reader, Summary,
};
use crate::accounts::deterministic_id;

const MAX_MEMBERS: usize = 10_000;
pub(super) const MAX_ACTIVITY_LOOKUPS: usize = 500;
const PLACE_LOOKUPS_AT_ONCE: usize = 4;
const SUMMARY_FRESH_FOR: Duration = Duration::from_secs(10 * 60);
const ACTIVE_WINDOW: TimeDelta = TimeDelta::days(7);
const JOINED_WINDOW: TimeDelta = TimeDelta::days(30);
pub(super) const GRAPH_DAYS: usize = 52 * 7;
const MAX_EVENTS: usize = 200;

type Clock = Box<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct UserMapService {
    directory: Arc<dyn Directory>,
    admins: Arc<dyn AdminChecker>,
    now: Clock,
    cached: Mutex<Option<Summary>>,
}

impl UserMapService {
    pub fn new(directory: Arc<dyn Directory>, admins: Arc<dyn AdminChecker>) -> Self {
        Self::with_clock(directory, admins, Utc::now)
    }

    pub fn with_clock(
        directory: Arc<dyn Directory>,
        admins: Arc<dyn AdminChecker>,
        now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        Self {
            directory,
            admins,
            now: Box::new(now),
            cached: Mutex::new(None),
        }
    }

    async fn read(&self) -> Result<Summary, Error> {
        let (members, total) = self
            .directory
            .members(MAX_MEMBERS)
            .await
            .map_err(Error::ListMembers)?;
        let activities = self.activities_for(&members).await?;
        Ok(summarize(members, activities, total, (self.now)()))
    }

    async fn activities_for(&self, members: &[Member]) -> Result<Vec<MemberActivity>, Error> {
        let ids: Vec<(usize, String)> = members
            .iter()
            .take(MAX_ACTIVITY_LOOKUPS)
            .map(|member| member.clerk_user_id.clone())
            .enumerate()
            .collect();
        let mut found: Vec<(usize, MemberActivity)> = stream::iter(ids)
            .map(|(index, id)| {
                let directory = self.directory.clone();
                async move {
                    let activity = directory
                        .activity(&id)
                        .await
                        .map_err(Error::MemberActivity)?;
                    Ok::<_, Error>((index, activity))
                }
            })
            .buffer_unordered(PLACE_LOOKUPS_AT_ONCE)
            .try_collect()
            .await?;
        found.sort_by_key(|(index, _)| *index);
        Ok(found.into_iter().map(|(_, activity)| activity).collect())
    }
}

#[async_trait]
impl Reader for UserMapService {
    async fn summary(&self, admin_id: Uuid) -> Result<Summary, Error> {
        let admin = self
            .admins
            .is_admin(admin_id)
            .await
            .map_err(Error::CheckAdmin)?;
        if !admin {
            return Err(Error::NotAdmin);
        }
        let mut cached = self.cached.lock().await;
        if let Some(summary) = cached.as_ref() {
            let age = (self.now)().signed_duration_since(summary.read_at);
            if age.to_std().map_or(true, |age| age < SUMMARY_FRESH_FOR) {
                return Ok(summary.clone());
            }
        }
        let summary = self.read().await?;
        *cached = Some(summary.clone());
        Ok(summary)
    }
}

struct DayCounter {
    first: NaiveDate,
    days: Vec<DayView>,
}

impl DayCounter {
    fn new(now: DateTime<Utc>) -> Self {
        let today = now.date_naive();
        let first = today
            .checked_sub_days(Days::new(GRAPH_DAYS as u64 - 1))
            .unwrap_or(today);
        let days = first
            .iter_days()
            .take(GRAPH_DAYS)
            .map(|day| DayView {
                date: day.format("%Y-%m-%d").to_string(),
                active: 0,
            })
            .collect();
        Self { first, days }
    }

    fn offset(&self, at: DateTime<Utc>) -> i64 {
        at.date_naive().signed_duration_since(self.first).num_days()
    }

    fn mark(&self, active: &mut BTreeSet<usize>, from: DateTime<Utc>, until: DateTime<Utc>) {
        let first = self.offset(from).max(0);
        let last = self.offset(until.max(from)).min(self.days.len() as i64 - 1);
        active.extend((first..=last).map(|index| index as usize));
    }

    fn add(&mut self, active: BTreeSet<usize>) {
        for index in active {
            self.days[index].active += 1;
        }
    }
}

fn summarize(
    members: Vec<Member>,
    activities: Vec<MemberActivity>,
    total: i64,
    now: DateTime<Utc>,
) -> Summary {
    let within = |at: DateTime<Utc>, window: TimeDelta| now.signed_duration_since(at) <= window;
    let mut summary = Summary {
        total,
        active_7d: 0,
        joined_30d: 0,
        unplaced: 0,
        truncated: total > members.len() as i64,
        members: Vec::with_capacity(members.len()),
        events: Vec::new(),
        days: Vec::new(),
        read_at: now,
    };
    let mut days = DayCounter::new(now);
    let histories = activities
        .into_iter()
        .map(Some)
        .chain(std::iter::repeat_with(|| None));
    for (member, history) in members.into_iter().zip(histories) {
        let has_history = history.is_some();
        let activity = history.unwrap_or_default();
        if member
            .last_active_at
            .is_some_and(|at| within(at, ACTIVE_WINDOW))
        {
            summary.active_7d += 1;
        }
        if within(member.joined_at, JOINED_WINDOW) {
            summary.joined_30d += 1;
        }
        if activity.place.country.is_empty() {
            summary.unplaced += 1;
        }
        let mut active = BTreeSet::new();
        days.mark(&mut active, member.joined_at, member.joined_at);
        if let Some(at) = member.last_active_at {
            days.mark(&mut active, at, at);
        }
        summary.events.push(EventView {
            kind: EventKind::Joined,
            at: member.joined_at,
            member_id: member.clerk_user_id.clone(),
            name: member.name.clone(),
            city: activity.place.city.clone(),
            country: activity.place.country.clone(),
            device: String::new(),
            browser: String::new(),
        });
        let mut recent_sign_ins = 0;
        for sign_in in activity.sign_ins {
            days.mark(&mut active, sign_in.at, sign_in.last_active_at);
            if within(sign_in.at, JOINED_WINDOW) {
                recent_sign_ins += 1;
            }
            summary.events.push(EventView {
                kind: EventKind::SignedIn,
                at: sign_in.at,
                member_id: member.clerk_user_id.clone(),
                name: member.name.clone(),
                city: sign_in.place.city,
                country: sign_in.place.country,
                device: sign_in.device,
                browser: sign_in.browser,
            });
        }
        days.add(active);
        let first_id = if member.original_clerk_user_id.is_empty() {
            &member.clerk_user_id
        } else {
            &member.original_clerk_user_id
        };
        summary.members.push(MemberView {
            account_id: deterministic_id(first_id).to_string(),
            id: member.clerk_user_id,
            name: member.name,
            image_url: member.image_url,
            city: activity.place.city,
            country: activity.place.country,
            joined_at: member.joined_at,
            last_active_at: member.last_active_at,
            sign_ins_30d: recent_sign_ins,
            has_history,
        });
    }
    summary.events.sort_by(|left, right| right.at.cmp(&left.at));
    summary.events.truncate(MAX_EVENTS);
    summary.days = days.days;
    summary
}
