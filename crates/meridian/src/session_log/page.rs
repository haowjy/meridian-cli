//! Which turns or items a page has: those around what was asked for, as many as fit.

/// A turn, or one of its items from 1. With 0 it is the turn itself, which comes before them.
pub type Place = (usize, usize);

/// A page is at most so many bytes, or a single turn or item.
pub const BUDGET: usize = 8000;
/// The turns on a page.
pub const USUAL: usize = 8;

/// What was asked for. Without any place it is the newest.
#[derive(Debug, Clone, Copy, Default)]
pub struct Window {
    pub from: Option<Place>,
    pub before: Option<Place>,
    pub around: Option<Place>,
    pub limit: Option<usize>,
}

impl Window {
    pub fn is_placed(&self) -> bool {
        self.from.or(self.before).or(self.around).is_some()
    }
}

/// As it is printed and typed.
pub fn name((turn, item): Place) -> String {
    match item {
        0 => turn.to_string(),
        item => format!("{turn}.{item}"),
    }
}

/// All that there is to page through, whichever of it is shown.
pub struct Bounds {
    pub first: Place,
    pub last: Place,
    /// Right after the last.
    pub end: Place,
    pub unit: &'static str,
}

impl Bounds {
    /// Moves a place that isn't there to the nearest one that is, and says so.
    pub fn hold(&self, asked: Window) -> (Window, Option<String>) {
        let (first, last) = (name(self.first), name(self.last));
        let unit = self.unit;
        let past = |it: Place| match unit {
            "item" => format!("Item {} is past the last item ({last})", name(it)),
            _ => format!("Turn {} is past the last turn ({last})", name(it)),
        };
        let early = |it: Place| format!("Turn {} is before the first turn ({first})", name(it));
        if let Some(around) = asked.around {
            let moved = |to| Window {
                around: Some(to),
                ..asked
            };
            return match around {
                it if it >= self.end => (
                    moved(self.last),
                    Some(format!("{}; showing around {last}.", past(it))),
                ),
                it if it < self.first => (
                    moved(self.first),
                    Some(format!("{}; showing around {first}.", early(it))),
                ),
                _ => (asked, None),
            };
        }
        let from_only = |from| Window {
            from: Some(from),
            before: None,
            ..asked
        };
        if let Some(before) = asked.before
            && before <= self.first
            && asked.from.is_none_or(|it| it < self.first)
        {
            let note = format!("No {unit}s before {}; showing from {first}.", name(before));
            return (from_only(self.first), Some(note));
        }
        let mut held = asked;
        let mut note = None;
        match asked.from {
            Some(from) if from >= self.end => {
                let note = format!("{}; showing from {last}.", past(from));
                return (from_only(self.last), Some(note));
            }
            Some(from) if from < self.first => {
                held.from = Some(self.first);
                note = Some(format!("{}; showing from {first}.", early(from)));
            }
            _ => {}
        }
        if let Some(before) = asked.before.filter(|it| *it > self.end) {
            held.before = Some(self.end);
            note = note.or_else(|| Some(format!("{}; showing up to {last}.", past(before))));
        }
        (held, note)
    }
}

/// Of a list of units: those from `start` until before `end`.
#[derive(Debug, Default)]
pub struct Page {
    pub start: usize,
    pub end: usize,
    /// The one that was asked for. Absent on an empty page.
    pub focus: Option<usize>,
    /// The nearest that isn't on the page, on each side.
    pub previous: Option<usize>,
    pub next: Option<usize>,
    /// There was no room for all that comes before `Window::before`.
    pub is_cut: bool,
}

/// `size` says how many bytes a unit takes, and is only asked of those that may be on the page. `usual` is how many there are without a
/// `limit`; absent for as many as fit. The newest page has nothing before `not_before` unless there is nothing else.
pub fn select(
    places: &[Place],
    window: &Window,
    usual: Option<usize>,
    not_before: Place,
    mut size: impl FnMut(usize) -> usize,
) -> Page {
    let find = |place: Place| places.partition_point(|it| *it < place);
    let existing = |at: usize| (at < places.len()).then_some(at);
    if places.is_empty() {
        return Page::default();
    }
    let mut most = window.limit.or(usual);
    let mut bound = None;
    let (focus, lowest, highest) = if let Some(around) = window.around {
        most = most.or(Some(USUAL));
        (find(around).min(places.len() - 1), 0, places.len())
    } else if let Some(from) = window.from {
        let start = find(from);
        let end = window.before.map_or(places.len(), find);
        if start >= end {
            return Page {
                previous: start.checked_sub(1),
                next: existing(end),
                ..Page::default()
            };
        }
        if window.before.is_some() {
            (bound, most) = (Some(end), None);
        }
        (start, start, end)
    } else {
        let end = window.before.map_or(places.len(), find);
        let Some(focus) = end.checked_sub(1) else {
            return Page {
                next: existing(end),
                ..Page::default()
            };
        };
        let lowest = match window.before {
            None => find(not_before).min(focus),
            Some(_) => 0,
        };
        (focus, lowest, end)
    };
    let (mut start, mut end) = (focus, focus + 1);
    let mut used = size(focus);
    let (mut goes_back, mut goes_on) = (true, true);
    let has_room = |start: usize, end: usize| most.is_none_or(|it| end - start < it);
    while has_room(start, end) && (goes_back || goes_on) {
        if goes_back {
            goes_back = start > lowest && take(&mut used, size(start - 1));
            start -= usize::from(goes_back);
        }
        if goes_on && has_room(start, end) {
            goes_on = end < highest && take(&mut used, size(end));
            end += usize::from(goes_on);
        }
    }
    Page {
        start,
        end,
        focus: Some(focus),
        previous: start.checked_sub(1),
        next: existing(end),
        is_cut: bound.is_some_and(|it| end < it),
    }
}

fn take(used: &mut usize, size: usize) -> bool {
    let fits = *used + size <= BUDGET;
    *used += if fits { size } else { 0 };
    fits
}
