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
/// Places past an end show the nearest page.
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
    let last = places.len() - 1;
    let mut most = window.limit.or(usual);
    let mut bound = None;
    let (focus, lowest, highest) = if let Some(around) = window.around {
        most = most.or(Some(USUAL));
        (find(around).min(last), 0, places.len())
    } else if let Some(from) = window.from {
        let start = find(from);
        match window.before {
            None => {
                let start = start.min(last);
                (start, start, places.len())
            }
            Some(before) => {
                let end = find(before);
                if start == places.len() {
                    (last, last, places.len())
                } else if end == 0 {
                    (0, 0, places.len())
                } else if start >= end {
                    return Page {
                        previous: start.checked_sub(1),
                        next: existing(end),
                        ..Page::default()
                    };
                } else {
                    (bound, most) = (Some(end), None);
                    (start, start, end)
                }
            }
        }
    } else if let Some(before) = window.before {
        match find(before) {
            0 => (0, 0, places.len()),
            end => (end - 1, 0, end),
        }
    } else {
        let lowest = find(not_before).min(last);
        (last, lowest, places.len())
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
