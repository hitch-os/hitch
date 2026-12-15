//! The window's own title bar and frame, the same on Windows and Linux: the system frame is
//! turned off, the header doubles as the title bar (drag to move, double-click to maximize)
//! and thin edges around the page resize the window. Moving and resizing are handed to the
//! system, so snapping to screen edges keeps working.

use crate::Message;
use crate::style::{self, INK, WHITE};
use iced::widget::{button, column, container, mouse_area, row, space, stack, svg};
use iced::window::{self, Direction};
use iced::{Alignment, Element, Length, Padding, Task, mouse};

type E<'a> = Element<'a, Message>;

#[derive(Debug, Clone, Copy)]
pub enum Chrome {
    Drag,
    Resize(Direction),
    Minimize,
    ToggleMaximize,
    Close,
    /// The window changed size: ask whether it is maximized now.
    Resized,
}

/// Carry out a title bar action on the app's window.
pub fn act(c: Chrome) -> Task<Message> {
    window::latest().then(move |id| {
        let Some(id) = id else {
            return Task::none();
        };
        match c {
            Chrome::Drag => window::drag(id),
            Chrome::Resize(d) => window::drag_resize(id, d),
            Chrome::Minimize => window::minimize(id, true),
            Chrome::ToggleMaximize => window::toggle_maximize(id),
            Chrome::Close => window::close(id),
            Chrome::Resized => window::is_maximized(id).map(Message::Maximized),
        }
    })
}

/// The header as a title bar: drag anywhere on it to move the window, double-click to
/// maximize or restore. The window buttons sit in the top right corner.
pub fn title_bar<'a>(header: E<'a>, maximized: bool) -> E<'a> {
    let drag = mouse_area(container(header).width(Length::Fill))
        .on_press(Message::Window(Chrome::Drag))
        .on_double_click(Message::Window(Chrome::ToggleMaximize));
    row![
        drag,
        row![
            control(MINIMIZE, Chrome::Minimize, false),
            control(
                if maximized { RESTORE } else { MAXIMIZE },
                Chrome::ToggleMaximize,
                false
            ),
            control(CLOSE, Chrome::Close, true),
        ]
        .spacing(2)
        .padding(Padding::new(0.0).top(10).right(12)),
    ]
    .align_y(Alignment::Center)
    .into()
}

/// One window button, 34×28, rounded on hover. The glyph is drawn in a 34×28 picture that
/// fills the button, so the picture's hover is the button's hover.
fn control(glyph: &'static str, action: Chrome, close: bool) -> E<'static> {
    let icon = svg(svg::Handle::from_memory(glyph.as_bytes()))
        .width(34)
        .height(28)
        .style(move |_, status| svg::Style {
            color: Some(if close && status == svg::Status::Hovered {
                WHITE
            } else {
                INK
            }),
        });
    button(icon)
        .padding(0)
        .on_press(Message::Window(action))
        .style(move |_, status| style::window_button(close, status))
        .into()
}

/// Invisible edges around the page that resize the window (none while it is maximized).
pub fn frame<'a>(page: E<'a>, maximized: bool) -> E<'a> {
    if maximized {
        return page;
    }
    const EDGE: f32 = 5.0;
    const CORNER: f32 = 12.0;
    let edge = |w: Length, h: Length, d: Direction| -> E<'a> {
        let cursor = match d {
            Direction::North | Direction::South => mouse::Interaction::ResizingVertically,
            Direction::East | Direction::West => mouse::Interaction::ResizingHorizontally,
            Direction::NorthWest | Direction::SouthEast => {
                mouse::Interaction::ResizingDiagonallyDown
            }
            Direction::NorthEast | Direction::SouthWest => mouse::Interaction::ResizingDiagonallyUp,
        };
        mouse_area(space().width(w).height(h))
            .interaction(cursor)
            .on_press(Message::Window(Chrome::Resize(d)))
            .into()
    };
    let (fill, e, c) = (Length::Fill, Length::Fixed(EDGE), Length::Fixed(CORNER));
    let band =
        |a, mid, b| -> E<'a> { row![edge(c, e, a), edge(fill, e, mid), edge(c, e, b)].into() };
    let edges = column![
        band(Direction::NorthWest, Direction::North, Direction::NorthEast),
        row![
            edge(e, fill, Direction::West),
            space().width(fill),
            edge(e, fill, Direction::East)
        ]
        .height(fill),
        band(Direction::SouthWest, Direction::South, Direction::SouthEast),
    ];
    stack![page, edges].into()
}

const MINIMIZE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="34" height="28" viewBox="0 0 34 28"><path d="M13 14.5h8" stroke="#000" stroke-width="1"/></svg>"##;
const MAXIMIZE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="34" height="28" viewBox="0 0 34 28"><rect x="13.5" y="10.5" width="7" height="7" rx="1.2" fill="none" stroke="#000" stroke-width="1"/></svg>"##;
const RESTORE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="34" height="28" viewBox="0 0 34 28"><rect x="13.5" y="12.5" width="5.5" height="5.5" rx="1" fill="none" stroke="#000" stroke-width="1"/><path d="M15.5 10.5h4a1.5 1.5 0 0 1 1.5 1.5v4" fill="none" stroke="#000" stroke-width="1"/></svg>"##;
const CLOSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="34" height="28" viewBox="0 0 34 28"><path d="M13.5 10.5l7 7M20.5 10.5l-7 7" stroke="#000" stroke-width="1" stroke-linecap="round"/></svg>"##;
