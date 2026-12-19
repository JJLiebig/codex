//! Lay out the unfiltered account list before the picker slices its viewport.
use std::collections::HashMap;

use super::GenericDisplayRow;
use crate::account_picker::AccountPickerCandidate;
use crate::line_truncation::middle_label;
use crate::line_truncation::span_width;
use crate::live_wrap::take_prefix_by_width;
use crate::subscription::SubscriptionDisplay;
use crate::width::display_width;
use codex_model_provider::DaybreakStatus;
use codex_protocol::account::PlanType;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Account,
    Plan,
    Resets,
    Primary,
    PrimaryTime,
    Weekly,
    Renews,
    Daybreak,
    Status,
}

struct Column {
    field: Field,
    cells: Vec<String>,
    width: usize,
}

fn columns(accounts: &[AccountPickerCandidate], available: usize) -> (Vec<Column>, &'static str) {
    use Field::*;

    let mut windows = accounts
        .iter()
        .filter(|a| a.five_hour_usage_left_percent.is_some())
        .map(|a| &a.primary_window_label);
    let window = windows.next();
    let mixed = windows.any(|label| Some(label) != window);
    let primary_header = match window {
        Some(label) if !mixed => format!("{label} left"),
        _ => "Primary".to_owned(),
    };
    let mut columns = Vec::new();
    for (field, header) in [
        (Account, "Account"),
        (Plan, "Plan"),
        (Resets, "Resets"),
        (Primary, &primary_header),
        (PrimaryTime, ""),
        (Weekly, "Weekly"),
        (Renews, "Renews"),
        (Daybreak, "Daybreak"),
        (Status, "Status"),
    ] {
        let mut cells = vec![header.to_owned()];
        cells.extend(accounts.iter().map(|a| {
            match field {
                Account if a.is_default => format!("{} (default)", a.email),
                Account => a.email.clone(),
                Plan => a
                    .plan_type
                    .filter(|p| *p != PlanType::Unknown)
                    .map_or("", |plan| SubscriptionDisplay::Status.label(plan))
                    .to_owned(),
                Resets => a
                    .available_resets
                    .map_or_else(|| "-".to_owned(), |n| n.to_string()),
                Primary => match a.five_hour_usage_left_percent {
                    Some(n) if mixed => format!("{} {n}%", a.primary_window_label),
                    Some(n) => format!("{n}%"),
                    None => String::new(),
                },
                PrimaryTime if a.five_hour_usage_left_percent.is_none() => String::new(),
                PrimaryTime => a
                    .five_hour_reset
                    .as_ref()
                    .map_or_else(String::new, |time| format!("({time})")),
                Weekly => match a.weekly_usage_left_percent {
                    Some(n) => format!("{n}%"),
                    None if a.five_hour_usage_left_percent.is_none() => "?".to_owned(),
                    None => String::new(),
                },
                Renews => a.weekly_reset.clone().unwrap_or_default(),
                Daybreak => match a.daybreak {
                    Some(DaybreakStatus::Blue) => "Blue",
                    Some(DaybreakStatus::Red) => "Red",
                    Some(DaybreakStatus::Unavailable) => "—",
                    Some(DaybreakStatus::Unknown) => "?",
                    None => "",
                }
                .to_owned(),
                Status => {
                    let mut status = Vec::new();
                    if let Some(time) = &a.blocked_until {
                        status.push(format!("Unavailable until {time}"));
                    } else if a.blocked {
                        status.push("Unavailable".to_owned());
                    }
                    if a.in_use {
                        status.push("In use".to_owned());
                    }
                    status.join(", ")
                }
            }
        }));
        if matches!(field, Primary | PrimaryTime | Renews | Daybreak)
            && cells[1..].iter().all(String::is_empty)
        {
            continue;
        }
        let width = cells
            .iter()
            .map(|s| display_width(s))
            .max()
            .unwrap_or_default();
        columns.push(Column {
            field,
            cells,
            width,
        });
    }

    // Prefer tight spacing and fewer timestamps to losing account identity.
    for optional in [PrimaryTime, Renews, Plan, Resets, Daybreak] {
        let width = columns.iter().map(|c| c.width).sum::<usize>();
        if width + 2 * (columns.len() - 1) <= available {
            return (columns, "  ");
        }
        if width + columns.len() - 1 <= available {
            return (columns, " ");
        }
        let remaining = available.saturating_sub(width - columns[0].width + columns.len() - 1);
        if remaining >= 22
            && matches!(optional, Plan | Resets | Daybreak)
            && columns[0].try_shorten(remaining)
        {
            return (columns, " ");
        }
        columns.retain(|c| c.field != optional);
    }
    let rest = columns.iter().skip(1).map(|c| c.width + 1).sum::<usize>();
    let width = available.saturating_sub(rest).max(12);
    let account = &mut columns[0];
    if !account.try_shorten(width) {
        // No optional columns remain. Keep the domain prefix as well as the local part.
        account.width = width;
        for (label, candidate) in account.cells[1..].iter_mut().zip(accounts) {
            if display_width(label) > width
                && let Some((local, domain)) = candidate.email.rsplit_once('@')
            {
                let suffix = if candidate.is_default {
                    " (default)"
                } else {
                    ""
                };
                let room = width - suffix.len() - 1;
                let (domain, tail, used) = take_prefix_by_width(domain, room / 2);
                let end = if tail.is_empty() { "" } else { "…" };
                let local = middle_label(local, room - used - display_width(end));
                *label = format!("{local}@{domain}{end}{suffix}");
            }
        }
    }
    (columns, " ")
}

impl Column {
    // If different accounts would look identical, reclaim another column instead.
    fn try_shorten(&mut self, width: usize) -> bool {
        let original = self.width;
        self.width = original.min(width);
        let mut labels = HashMap::new();
        for (i, value) in self.cells.iter().enumerate().skip(1) {
            if let Some(previous) = labels.insert(self.cell(i), value)
                && previous != value
            {
                self.width = original;
                return false;
            }
        }
        true
    }

    fn cell(&self, index: usize) -> String {
        let value = &self.cells[index];
        let text = if self.field == Field::Account && display_width(value) > self.width {
            // Keep the local part visible when accounts differ only by its last digit.
            let (email, suffix) = value
                .strip_suffix(" (default)")
                .map_or((value.as_str(), ""), |email| (email, " (default)"));
            let room = self.width.saturating_sub(suffix.len());
            let label = if let Some((local, domain)) = email.rsplit_once('@') {
                let local_width = display_width(local);
                if local_width + 1 < room {
                    format!("{local}@{}", middle_label(domain, room - local_width - 1))
                } else {
                    middle_label(local, room)
                }
            } else {
                middle_label(email, room)
            };
            format!("{label}{suffix}")
        } else {
            value.clone()
        };
        let pad = " ".repeat(self.width.saturating_sub(display_width(&text)));
        if matches!(self.field, Field::Resets | Field::Primary | Field::Weekly) {
            format!("{pad}{text}")
        } else {
            format!("{text}{pad}")
        }
    }
}

pub(super) fn render(
    accounts: &[AccountPickerCandidate],
    rows: &mut [GenericDisplayRow],
    area: Rect,
    above: Rect,
    buf: &mut Buffer,
) {
    let prefixes = rows
        .iter()
        .map(|row| row.name_prefix_spans.iter().map(span_width).sum::<usize>())
        .collect::<Vec<_>>();
    let indent = prefixes.iter().copied().max().unwrap_or_default();
    let (columns, gap) = columns(accounts, usize::from(area.width).saturating_sub(indent));
    let line = |index| {
        columns
            .iter()
            .map(|c| c.cell(index))
            .collect::<Vec<_>>()
            .join(gap)
            .trim_end()
            .to_owned()
    };
    // Share the upper scroll indicator line, keeping the gutter clear for its arrow.
    if above.height > 0 {
        buf.set_line(
            area.x,
            above.y,
            &Line::from(format!("{}{}", " ".repeat(indent), line(0))).dim(),
            area.width,
        );
    }
    for (i, (row, prefix)) in rows.iter_mut().zip(prefixes).enumerate() {
        row.name = format!("{}{}", " ".repeat(indent - prefix), line(i + 1));
    }
}
