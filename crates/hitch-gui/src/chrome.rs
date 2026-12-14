//! The window's own title bar and frame, the same on Windows and Linux: the system frame is
//! turned off, the header doubles as the title bar (drag to move, double-click to maximize)
//! and thin edges around the page resize the window. Moving and resizing are handed to the
//! system, so snapping to screen edges keeps working.

use crate::Message;
use crate::style::{self, INK, WHITE};
use iced::widget::{button, column, container, mouse_area, row, space, stack, svg};
use iced::window::{self, Direction};
use iced::{Element, Length, Task, mouse};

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
    ]
    .into()
}

/// One window button, 46×32 like the system's. The glyph is drawn in a 46×32 picture that
/// fills the button, so the picture's hover is the button's hover.
fn control(glyph: &'static str, action: Chrome, close: bool) -> E<'static> {
    let icon = svg(svg::Handle::from_memory(glyph.as_bytes()))
        .width(46)
        .height(32)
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

const MINIMIZE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="46" height="32" viewBox="0 0 46 32"><path d="M18 16.5h10" stroke="#000" stroke-width="1"/></svg>"##;
const MAXIMIZE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="46" height="32" viewBox="0 0 46 32"><rect x="18.5" y="11.5" width="9" height="9" rx="1.5" fill="none" stroke="#000" stroke-width="1"/></svg>"##;
const RESTORE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="46" height="32" viewBox="0 0 46 32"><rect x="18.5" y="13.5" width="7" height="7" rx="1.2" fill="none" stroke="#000" stroke-width="1"/><path d="M20.5 11.5h5.5a1.5 1.5 0 0 1 1.5 1.5v5.5" fill="none" stroke="#000" stroke-width="1"/></svg>"##;
const CLOSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="46" height="32" viewBox="0 0 46 32"><path d="M18.5 11.5l9 9M27.5 11.5l-9 9" stroke="#000" stroke-width="1" stroke-linecap="round"/></svg>"##;
