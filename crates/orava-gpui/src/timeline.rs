//! 完整移植 app/src/features/clips/timelineScale.ts 与 ClipTimeline.tsx 的分桶、抽稀与文案格式化。
use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone};

const DAILY_DAYS: i64 = 7;
const WEEKLY_DAYS: i64 = 35;

pub const SNAP_RADIUS: f32 = 12.0;
pub const HORIZONTAL_LABEL_BUDGET: f32 = 54.0;
pub const VERTICAL_LABEL_BUDGET: f32 = 28.0;
pub const VISUAL_TICK_BUDGET: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Day,
    Week,
    Month,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineBucket {
    pub from: usize,
    pub through: usize,
    pub count: usize,
    pub tier: Tier,
    pub date: NaiveDate,
    pub end_date: NaiveDate,
}

#[derive(Clone, Debug)]
pub struct TimelineModel {
    pub count: usize,
    pub today: NaiveDate,
    pub buckets: Vec<TimelineBucket>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BucketKey {
    Day(i32),
    Week(i32),
    Month(i32, u32),
}

pub fn local_date_from_ms(ms: u64) -> Option<NaiveDate> {
    let millis = i64::try_from(ms).ok()?;
    Local
        .timestamp_millis_opt(millis)
        .single()
        .map(|dt| dt.date_naive())
}

/// 以本地自然日分段，不按“过去 N×24 小时”或 UTC 日期做界线。
pub fn build_timeline(times_ms: &[Option<u64>], today: NaiveDate) -> TimelineModel {
    build_timeline_dates(
        &times_ms
            .iter()
            .map(|t| t.and_then(local_date_from_ms))
            .collect::<Vec<_>>(),
        today,
    )
}

pub fn build_timeline_dates(dates: &[Option<NaiveDate>], today: NaiveDate) -> TimelineModel {
    let empty = TimelineModel {
        count: dates.len(),
        today,
        buckets: Vec::new(),
    };
    let mut buckets: Vec<TimelineBucket> = Vec::new();
    let mut previous_day: Option<NaiveDate> = None;
    let mut previous_key: Option<BucketKey> = None;

    for (index, date_opt) in dates.iter().enumerate() {
        let Some(date) = *date_opt else {
            return empty;
        };
        // 相关度排序、异常日期或非倒序记录，仍可按原顺序滚动，不假装能按日期定位。
        if previous_day.is_some_and(|prev| date > prev) {
            return empty;
        }
        let age = (today - date).num_days();
        let tier = if age < DAILY_DAYS {
            Tier::Day
        } else if age < WEEKLY_DAYS {
            Tier::Week
        } else {
            Tier::Month
        };
        let key = match tier {
            Tier::Month => BucketKey::Month(date.year(), date.month()),
            Tier::Week => {
                let offset = i64::from(date.weekday().num_days_from_monday());
                let start = date - Duration::days(offset);
                BucketKey::Week(start.num_days_from_ce())
            }
            Tier::Day => BucketKey::Day(date.num_days_from_ce()),
        };

        if previous_key == Some(key)
            && let Some(last) = buckets.last_mut()
        {
            last.through = index;
            last.count += 1;
            // 周/月边界与最近区间相接时，只描述这个分段中真实可访问的日期。
            last.date = date;
        } else {
            buckets.push(TimelineBucket {
                from: index,
                through: index,
                count: 1,
                tier,
                date,
                end_date: date,
            });
            previous_key = Some(key);
        }
        previous_day = Some(date);
    }

    TimelineModel {
        count: dates.len(),
        today,
        buckets,
    }
}

impl TimelineModel {
    pub fn span(&self) -> usize {
        if self.buckets.len() > 1 && self.buckets.last().is_some_and(|b| b.count == 1) {
            self.buckets.len() - 1
        } else {
            self.buckets.len()
        }
    }

    fn bucket_index_for(&self, index: f32) -> usize {
        let mut low = 0usize;
        let mut high = self.buckets.len().saturating_sub(1);
        while low < high {
            let middle = (low + high).div_ceil(2);
            if self.buckets[middle].from as f32 <= index {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        low
    }

    pub fn bucket_at(&self, position: f32) -> Option<&TimelineBucket> {
        if self.buckets.is_empty() {
            return None;
        }
        let span = self.span().max(1) as f32;
        let idx =
            ((position.clamp(0.0, 1.0) * span + 1e-6).floor() as usize).min(self.buckets.len() - 1);
        self.buckets.get(idx)
    }

    pub fn position_for_index(&self, index: f32) -> f32 {
        if self.count <= 1 {
            return 0.0;
        }
        if self.buckets.is_empty() {
            return (index / (self.count - 1) as f32).clamp(0.0, 1.0);
        }
        if index >= (self.count - 1) as f32 {
            return 1.0;
        }
        let bucket_index = self.bucket_index_for(index);
        let bucket = &self.buckets[bucket_index];
        let end = self
            .buckets
            .get(bucket_index + 1)
            .map_or(self.count - 1, |b| b.from);
        let denom = end.saturating_sub(bucket.from).max(1) as f32;
        let fraction = (index - bucket.from as f32) / denom;
        ((bucket_index as f32 + fraction) / self.span().max(1) as f32).clamp(0.0, 1.0)
    }

    pub fn index_at(&self, position: f32) -> f32 {
        if self.count <= 1 {
            return 0.0;
        }
        let ratio = position.clamp(0.0, 1.0);
        if ratio >= 1.0 {
            return (self.count - 1) as f32;
        }
        if self.buckets.is_empty() {
            return (self.count - 1) as f32 * ratio;
        }
        let segment = ratio * self.span().max(1) as f32;
        let bucket_index = (segment.floor() as usize).min(self.buckets.len() - 1);
        let bucket = &self.buckets[bucket_index];
        let end = self
            .buckets
            .get(bucket_index + 1)
            .map_or(self.count - 1, |b| b.from);
        bucket.from as f32
            + (segment - bucket_index as f32) * end.saturating_sub(bucket.from) as f32
    }

    pub fn settled_position(&self, value: f32, tolerance: f32) -> f32 {
        let segments = self.span() as f32;
        if segments <= 1.0 {
            return value;
        }
        let nearest = (value * segments).round() / segments;
        if (value - nearest).abs() <= tolerance.min(0.25 / segments) {
            nearest
        } else {
            value
        }
    }

    pub fn label_gap(&self, rail_length: f32) -> usize {
        ((self.buckets.len() as f32 * HORIZONTAL_LABEL_BUDGET) / rail_length.max(1.0))
            .ceil()
            .max(1.0) as usize
    }

    pub fn vertical_label_gap(&self, rail_length: f32) -> usize {
        ((self.buckets.len() as f32 * VERTICAL_LABEL_BUDGET) / rail_length.max(1.0))
            .ceil()
            .max(1.0) as usize
    }

    pub fn tick_gap(&self, rail_length: f32) -> usize {
        ((self.buckets.len() as f32 * VISUAL_TICK_BUDGET) / rail_length.max(1.0))
            .ceil()
            .max(1.0) as usize
    }

    pub fn short_label_lang(&self, bucket: &TimelineBucket, en: bool) -> String {
        let age = (self.today - bucket.date).num_days();
        if bucket.tier == Tier::Day && (0..=1).contains(&age) {
            return match (age == 0, en) {
                (true, false) => "今天",
                (false, false) => "昨天",
                (true, true) => "Today",
                (false, true) => "Yest.",
            }
            .to_owned();
        }
        match bucket.tier {
            Tier::Day | Tier::Week => format!("{}/{}", bucket.date.month(), bucket.date.day()),
            Tier::Month => {
                if en {
                    let months = [
                        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct",
                        "Nov", "Dec",
                    ];
                    let m = months[(bucket.date.month().saturating_sub(1) as usize).min(11)];
                    if bucket.date.year() == self.today.year() {
                        m.to_owned()
                    } else {
                        format!("{m} {}", bucket.date.year())
                    }
                } else if bucket.date.year() == self.today.year() {
                    format!("{}月", bucket.date.month())
                } else {
                    format!("{}年{}月", bucket.date.year(), bucket.date.month())
                }
            }
        }
    }

    pub fn full_label_lang(&self, bucket: &TimelineBucket, en: bool) -> String {
        let ymd = |d: NaiveDate| {
            if en {
                format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day())
            } else {
                format!("{}年{}月{}日", d.year(), d.month(), d.day())
            }
        };
        match bucket.tier {
            Tier::Day => ymd(bucket.date),
            Tier::Month => {
                if en {
                    format!("{:04}-{:02}", bucket.date.year(), bucket.date.month())
                } else {
                    format!("{}年{}月", bucket.date.year(), bucket.date.month())
                }
            }
            Tier::Week => {
                if bucket.date == bucket.end_date {
                    ymd(bucket.date)
                } else {
                    format!("{} – {}", ymd(bucket.date), ymd(bucket.end_date))
                }
            }
        }
    }

    pub fn bubble_text_lang(&self, position: f32, en: bool) -> String {
        let active_pos = self.position_for_index(self.index_at(position).round());
        let Some(active) = self.bucket_at(active_pos) else {
            let pct = (position.clamp(0.0, 1.0) * 100.0).round() as u32;
            return if en {
                format!("{pct}% of results")
            } else {
                format!("已加载结果的 {pct}%")
            };
        };
        let age = (self.today - active.date).num_days();
        let is_relative_day = active.tier == Tier::Day && (0..=1).contains(&age);
        if is_relative_day {
            format!(
                "{} · {}",
                self.short_label_lang(active, en),
                self.full_label_lang(active, en)
            )
        } else {
            self.full_label_lang(active, en)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(y, m, day)
    }

    #[test]
    fn buckets_cover_day_week_month_tiers_and_labels() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap_or_default();
        let dates = vec![
            d(2026, 12, 21), // 今天
            d(2026, 12, 21), // 今天
            d(2026, 12, 20), // 昨天
            d(2026, 12, 18), // 3 天前
            d(2026, 12, 11), // 上周 (age 10 -> week)
            d(2026, 12, 9),  // 上周同一自然周 (age 12 -> week, merges!)
            d(2026, 11, 12), // 上个月 (age 39 -> month)
            d(2026, 11, 5),  // 上个月同月 (age 46 -> month, merges!)
        ];
        let model = build_timeline_dates(&dates, today);
        assert_eq!(model.buckets.len(), 5);
        assert_eq!(model.buckets[0].tier, Tier::Day);
        assert_eq!(model.buckets[1].tier, Tier::Day);
        assert_eq!(model.buckets[2].tier, Tier::Day);
        assert_eq!(model.buckets[3].tier, Tier::Week);
        assert_eq!(model.buckets[3].count, 2);
        assert_eq!(model.buckets[4].tier, Tier::Month);
        assert_eq!(model.buckets[4].count, 2);

        assert_eq!(model.short_label_lang(&model.buckets[0], false), "今天");
        assert_eq!(model.short_label_lang(&model.buckets[1], false), "昨天");
        assert_eq!(model.short_label_lang(&model.buckets[2], false), "12/18");
        assert_eq!(model.short_label_lang(&model.buckets[3], false), "12/9");
        assert_eq!(model.short_label_lang(&model.buckets[4], false), "11月");
        assert_eq!(model.short_label_lang(&model.buckets[0], true), "Today");
        assert_eq!(model.short_label_lang(&model.buckets[4], true), "Nov");

        assert_eq!(model.bubble_text_lang(0.0, false), "今天 · 2026年12月21日");
        assert_eq!(model.bubble_text_lang(0.0, true), "Today · 2026-12-21");
        assert_eq!(
            model.bubble_text_lang(model.position_for_index(2.0), false),
            "昨天 · 2026年12月20日"
        );
        assert_eq!(model.bubble_text_lang(1.0, false), "2026年11月");
    }

    #[test]
    fn non_monotonic_dates_fall_back_to_empty_buckets() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap_or_default();
        let dates = vec![d(2026, 12, 19), d(2026, 12, 21)];
        let model = build_timeline_dates(&dates, today);
        assert!(model.buckets.is_empty());
        assert!((model.position_for_index(1.0) - 1.0).abs() < 1e-5);
        assert_eq!(model.bubble_text_lang(0.5, false), "已加载结果的 50%");
        assert_eq!(model.bubble_text_lang(0.5, true), "50% of results");
    }

    #[test]
    fn position_and_index_roundtrip() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap_or_default();
        let dates = vec![
            d(2026, 12, 21),
            d(2026, 12, 21),
            d(2026, 12, 20),
            d(2026, 12, 18),
            d(2026, 12, 10),
            d(2026, 11, 10),
        ];
        let model = build_timeline_dates(&dates, today);
        for i in 0..dates.len() {
            let p = model.position_for_index(i as f32);
            let back = model.index_at(p);
            assert!((back - i as f32).abs() < 1e-3, "idx={i} p={p} back={back}");
        }
    }
}
