// SPDX-License-Identifier: MIT

use kylver_protocol::automation::command::ScrollPx;

use super::{Code, Event, Input, Payload, Recipient, TargetRef};
use crate::session::images::Store;

fn mark_event(event: &Event, point: [u32; 2]) -> Result<Event, Code> {
    Ok(match event {
        Event::Click { click: true } => Event::ClickPx { click_px: point },
        Event::Hover { hover: true } => Event::HoverPx { hover_px: point },
        Event::SecondaryClick {
            secondary_click: true,
        } => Event::SecondaryClickPx {
            secondary_click_px: point,
        },
        Event::DoubleClick { double_click: true } => Event::DoubleClickPx {
            double_click_px: point,
        },
        Event::Wheel { wheel } => Event::ScrollPx {
            scroll_px: ScrollPx {
                point,
                steps: *wheel,
            },
        },
        _ => return Err(Code::Unsupported),
    })
}

fn origin(event: &mut Event) -> Result<&mut [u32; 2], Code> {
    match event {
        Event::ClickPx { click_px: point }
        | Event::HoverPx { hover_px: point }
        | Event::SecondaryClickPx {
            secondary_click_px: point,
        }
        | Event::DoubleClickPx {
            double_click_px: point,
        }
        | Event::ScrollPx {
            scroll_px: ScrollPx { point, .. },
        }
        | Event::DragPx {
            drag_px: [point, _],
        } => Ok(point),
        _ => Err(Code::Unsupported),
    }
}

pub(super) fn prepare(
    images: &Store,
    capture: &str,
    input: &Input,
) -> Result<(u64, Payload), Code> {
    let [event] = input.events.as_slice() else {
        return Err(Code::Unsupported);
    };
    let mut pointer = match &input.recipient {
        Recipient::Control(TargetRef::Mark { mark, .. }) => {
            mark_event(event, images.mark_pixel(capture, mark.get())?)?
        }
        Recipient::Image { .. } => event.clone(),
        _ => return Err(Code::Unsupported),
    };
    let pixel = origin(&mut pointer)?;
    let (revision, frame_id, point) = images.window_point(capture, *pixel)?;
    *pixel = point;
    if let Event::ClickPx { .. } = pointer {
        return Ok((revision, Payload::Click { frame_id, point }));
    }
    if let Event::DragPx { drag_px: [_, end] } = &mut pointer {
        *end = images.window_point(capture, *end)?.2;
        if point == *end {
            return Err(Code::InvalidArgument);
        }
    }
    Ok((revision, Payload::Pointer { frame_id, pointer }))
}

#[cfg(test)]
mod tests;
