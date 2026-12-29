//! The activity graph of the welcome: one cell a day in weeks of seven rows, as on a GitHub profile, five steps of
//! colour, the months above it and a line of totals under it. A cell counts the answers of the models on that day, in
//! local time, subagents included (the caller counts them, see `spidair_usage::activity`).
//!
//! A day before the first record is a faint dot: nothing is known of it. A day since then without an answer is an empty
//! cell. A day to come is blank.

use super::welcome_data::{Activity, DayUse};

/// The rows of the graph: a week.
pub const DAYS: usize = 7;
/// The columns of a week: the cell and a blank, about as wide as a row is high.
const WEEK_COLS: usize = 2;
/// The columns before the first week: `Mon `.
const LABEL_COLS: usize = 4;
/// The most weeks shown: a year.
const MOST_WEEKS: usize = 53;

/// One cell of the graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cell {
    /// Before the first record or after today.
    Outside,
    /// How much was done, from 0 (nothing) to 4.
    Level(u8),
}

/// The graph for some width: its month row, and its cells by weekday (Monday first) and week.
#[derive(Debug, Clone, PartialEq)]
pub struct Graph {
    /// `(week, "Nov")`, where a month begins and its name has room.
    pub months: Vec<(usize, &'static str)>,
    /// `DAYS` rows of one cell a week, the oldest week first.
    pub rows: [Vec<Cell>; DAYS],
    /// The days shown that have a record, the oldest first.
    pub shown: Vec<DayUse>,
}

/// How many weeks fit in `width` columns.
#[must_use]
pub fn weeks_in(width: usize) -> usize {
    // The last week needs no blank after it.
    (width + 1)
        .saturating_sub(LABEL_COLS)
        .div_euclid(WEEK_COLS)
        .min(MOST_WEEKS)
}

/// The weekday of `day` (days since 1970-01-01, a Thursday): Monday is 0.
fn weekday(day: i32) -> usize {
    usize::try_from((day + 3).rem_euclid(7)).unwrap_or(0)
}

/// The month (1 to 12) and the day of the month of `day` (Hinnant's `civil_from_days`).
#[must_use]
pub fn civil(day: i32) -> (i32, u8, u8) {
    let z = i64::from(day) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let small = |n: i64| u8::try_from(n).unwrap_or(1);
    (i32::try_from(y).unwrap_or(0), small(m), small(d))
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The name of month `m` (1 to 12).
#[must_use]
pub fn month_name(m: u8) -> &'static str {
    MONTHS[usize::from(m.clamp(1, 12)) - 1]
}

/// The bounds between the levels 1 to 4: the quarters of the days with any use, so one wild day does not turn all others
/// pale.
fn bounds(days: &[DayUse]) -> [u64; 3] {
    let mut used: Vec<u64> = days.iter().map(|d| d.answers).filter(|&n| n > 0).collect();
    used.sort_unstable();
    let at = |quarter: usize| used.get(used.len() * quarter / 4).copied().unwrap_or(u64::MAX);
    [at(1), at(2), at(3)]
}

fn level(answers: u64, bounds: [u64; 3]) -> u8 {
    if answers == 0 {
        return 0;
    }
    1 + bounds.iter().map(|&b| u8::from(answers >= b)).sum::<u8>()
}

impl Graph {
    /// The graph of the last `weeks` weeks of `activity`, or of all of them since the week of its first day: it begins there
    /// and grows, so nobody looks at months before spidair.
    #[must_use]
    pub fn new(activity: &Activity, weeks: usize) -> Self {
        let today = activity.today;
        let monday_of = |day: i32| day - i32::try_from(weekday(day)).unwrap_or(0);
        let since = (monday_of(today) - monday_of(activity.first_day)).max(0);
        let weeks = weeks.min(usize::try_from(since).unwrap_or(0) / DAYS + 1);
        let span = i32::try_from(weeks.saturating_sub(1) * DAYS).unwrap_or(0);
        let monday = monday_of(today) - span;
        let index = |day: i32| usize::try_from(day - activity.first_day).ok();
        let from = index(monday).unwrap_or(0).min(activity.days.len());
        let shown = activity.days[from..].to_vec();
        let bounds = bounds(&shown);
        let cell = |day: i32| {
            index(day)
                .and_then(|i| activity.days.get(i))
                .map_or(Cell::Outside, |use_of| Cell::Level(level(use_of.answers, bounds)))
        };
        let day_at = |week: usize, row: usize| monday + i32::try_from(week * DAYS + row).unwrap_or(0);
        let rows = std::array::from_fn(|row| (0..weeks).map(|week| cell(day_at(week, row))).collect());
        let mut months: Vec<(usize, &'static str)> = Vec::new();
        for week in 0..weeks {
            // The week a month begins in has its first day; the graph's first week names the month it starts in.
            let (_, m, d) = civil(day_at(week, DAYS - 1));
            let starts = usize::from(d) <= DAYS;
            // A name takes two weeks: the first one goes when the next month begins right after it.
            if week == 0 && !starts {
                months.push((0, month_name(civil(monday).1)));
            } else if starts {
                months.pop_if(|(at, _)| week - *at < 2);
                months.push((week, month_name(m)));
            }
        }
        // No room for a name that begins in the last week.
        months.retain(|&(week, _)| week + 2 <= weeks || weeks < 2);
        Self { months, rows, shown }
    }
}

/// What the line under the graph says of the days shown.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Totals {
    /// Days with an answer.
    pub active: usize,
    /// Days in a row up to today, or up to yesterday while today has none yet.
    pub streak: usize,
    /// Sessions begun.
    pub sessions: u64,
    /// Subagent runs begun.
    pub runs: u64,
    /// Answers.
    pub answers: u64,
    /// What the answers cost at the prices of the API, in dollars.
    pub cost: f64,
}

/// The totals of `shown`, whose last day is today.
#[must_use]
pub fn totals(shown: &[DayUse]) -> Totals {
    let used = |d: &&DayUse| d.answers > 0;
    let mut back = shown.iter().rev().peekable();
    if back.peek().is_some_and(|today| today.answers == 0) {
        back.next();
    }
    Totals {
        active: shown.iter().filter(used).count(),
        streak: back.take_while(used).count(),
        sessions: shown.iter().map(|d| d.sessions).sum(),
        runs: shown.iter().map(|d| d.runs).sum(),
        answers: shown.iter().map(|d| d.answers).sum(),
        cost: shown.iter().map(|d| d.cost_usd).sum(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn days(answers: &[u64]) -> Vec<DayUse> {
        let day = |&answers| DayUse {
            answers,
            sessions: 1,
            runs: 2,
            cost_usd: 0.5,
        };
        answers.iter().map(day).collect()
    }

    /// Thursday, 1 January 1970, is day 0.
    #[test]
    fn days_have_their_date_and_weekday() {
        for (day, date, weekday_of) in [
            (0, (1970, 1, 1), 3),
            (-1, (1969, 12, 31), 2),
            (19_675, (2023, 11, 14), 1),
            (20_819, (2027, 1, 1), 4),
            (11_016, (2000, 2, 29), 1),
        ] {
            assert_eq!(civil(day), date);
            assert_eq!(weekday(day), weekday_of, "{date:?}");
        }
    }

    #[test]
    fn a_week_is_a_column_from_the_first_record_on() {
        // Tuesday, with a record since the Tuesday two weeks before; both Mondays between without use.
        let activity = Activity {
            first_day: 19_661,
            today: 19_675,
            days: days(&[0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 0, 8]),
            counting: false,
        };
        for (most, weeks) in [(53, 3), (3, 3), (2, 2), (1, 1)] {
            assert_eq!(Graph::new(&activity, most).rows[0].len(), weeks, "at most {most}");
        }
        let graph = Graph::new(&activity, 53);
        let column = |week: usize| graph.rows.iter().map(|row| row[week]).collect::<Vec<_>>();
        assert_eq!(column(0)[0], Cell::Outside, "before the first record");
        assert_eq!(column(0)[1..], [Cell::Level(0); 6], "a day without use is a square");
        assert_eq!(column(1), [0, 1, 2, 2, 3, 3, 4].map(Cell::Level));
        assert_eq!(column(2)[..2], [0, 4].map(Cell::Level));
        assert_eq!(column(2)[2..], [Cell::Outside; 5]);
    }

    #[test]
    fn one_wild_day_does_not_turn_the_others_pale() {
        let bounds = bounds(&days(&[10, 20, 30, 40_000]));
        assert_eq!([0, 10, 20, 30, 40_000].map(|n| level(n, bounds)), [0, 1, 2, 3, 4]);
        assert_eq!(level(5, super::bounds(&days(&[5]))), 4, "a first day is a full one");
    }

    #[test]
    fn the_streak_counts_to_yesterday_while_today_has_nothing_yet() {
        assert_eq!(totals(&days(&[1, 0, 1, 1])).streak, 2);
        assert_eq!(totals(&days(&[1, 0, 1, 1, 0])).streak, 2);
        assert_eq!(totals(&days(&[1, 1, 0, 0])).streak, 0);
        let all = totals(&days(&[3, 0, 4]));
        assert_eq!((all.active, all.sessions, all.runs, all.answers), (2, 3, 6, 7));
        assert!((all.cost - 1.5).abs() < 1e-9);
        assert_eq!(totals(&[]), Totals::default());
    }

    #[test]
    fn months_stand_over_the_week_they_begin_in_and_never_run_into_each_other() {
        let activity = Activity {
            first_day: 19_275,
            today: 19_675,
            days: days(&[1; 401]),
            counting: false,
        };
        for weeks in 1..=MOST_WEEKS {
            let months = Graph::new(&activity, weeks).months;
            assert!(months.windows(2).all(|m| m[1].0 - m[0].0 >= 2), "{weeks}: {months:?}");
        }
        let months = Graph::new(&activity, 7).months;
        assert_eq!(
            months,
            [(0, "Oct"), (4, "Nov")],
            "the week of 30 October to 5 November is the fifth"
        );
        assert_eq!((weeks_in(34), weeks_in(4), weeks_in(500)), (15, 0, MOST_WEEKS));
    }
    #[test]
    fn the_calendar_dates_hold_at_leap_days_year_ends_and_centuries() {
        for (day, date) in [
            (-1, (1969, 12, 31)),
            (0, (1970, 1, 1)),
            (59, (1970, 3, 1)),
            (60, (1970, 3, 2)),
            (424, (1971, 3, 1)),
            (789, (1972, 2, 29)),
            (10_956, (1999, 12, 31)),
            (11_016, (2000, 2, 29)),
            (11_017, (2000, 3, 1)),
            (11_322, (2000, 12, 31)),
            (19_782, (2024, 2, 29)),
            (19_783, (2024, 3, 1)),
            (47_481, (2099, 12, 31)),
            (47_482, (2100, 1, 1)),
            (47_540, (2100, 2, 28)),
            (47_541, (2100, 3, 1)),
            (157_053, (2399, 12, 31)),
            (157_113, (2400, 2, 29)),
            (157_114, (2400, 3, 1)),
        ] {
            assert_eq!(civil(day), date, "day {day}");
        }
        for (width, weeks) in [
            (4, 0),
            (5, 1),
            (6, 1),
            (7, 2),
            (8, 2),
            (9, 3),
            (34, 15),
            (500, MOST_WEEKS),
        ] {
            assert_eq!(weeks_in(width), weeks, "width {width}");
        }
    }
}
