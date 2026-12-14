//! A lightweight dropdown picker whose menu uses Hitch's own thin, pill-rounded scrollbar
//! (`style::scroll`) and soft drop shadow instead of Iced's default `pick_list` overlay.

use crate::style;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Clipboard, Shell, mouse, overlay, renderer};
use iced::widget::{Column, button, container, row, scrollable, space, text};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Length, Padding, Point, Rectangle,
    Shadow, Size, Theme, Vector, keyboard,
};
use std::fmt::Display;

const DEFAULT_MAX_HEIGHT: f32 = 320.0;
const MENU_GAP: f32 = 4.0;

#[derive(Default)]
struct State {
    is_open: bool,
    hovered: bool,
}

pub struct Picker<'a, T, Message> {
    options: Vec<T>,
    selected: Option<T>,
    on_select: Box<dyn Fn(T) -> Message + 'a>,
    width: Length,
    text_size: f32,
    padding: Padding,
    max_height: f32,
    trigger: Element<'a, Message>,
    menu_content: Element<'a, Message>,
}

/// Build a styled Hitch dropdown picker matching the rest of the UI.
pub fn picker<'a, T, Message>(
    options: impl IntoIterator<Item = T>,
    selected: Option<T>,
    on_select: impl Fn(T) -> Message + 'a,
) -> Picker<'a, T, Message>
where
    T: Clone + PartialEq + Display + 'a,
    Message: Clone + 'a,
{
    let options: Vec<T> = options.into_iter().collect();
    let on_select: Box<dyn Fn(T) -> Message + 'a> = Box::new(on_select);
    let mut p = Picker {
        options,
        selected,
        on_select,
        width: Length::Shrink,
        text_size: 14.0,
        padding: Padding::from([6, 10]),
        max_height: DEFAULT_MAX_HEIGHT,
        trigger: space().into(),
        menu_content: space().into(),
    };
    p.rebuild();
    p
}

impl<'a, T, Message> Picker<'a, T, Message>
where
    T: Clone + PartialEq + Display + 'a,
    Message: Clone + 'a,
{
    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self.rebuild();
        self
    }

    pub fn text_size(mut self, size: f32) -> Self {
        self.text_size = size;
        self.rebuild();
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self.rebuild();
        self
    }

    pub fn menu_height(mut self, height: f32) -> Self {
        self.max_height = height;
        self.rebuild();
        self
    }

    fn rebuild(&mut self) {
        let label = self
            .selected
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        self.trigger = container(
            row![
                text(label)
                    .size(self.text_size)
                    .color(style::INK)
                    .wrapping(text::Wrapping::None),
                space::horizontal(),
                text("▾").size(self.text_size).color(style::MUTED),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding(self.padding)
        .width(self.width)
        .into();

        let mut list = Column::new().spacing(2).padding([0, 4]);
        for opt in &self.options {
            let is_selected = self.selected.as_ref() == Some(opt);
            let msg = (self.on_select)(opt.clone());
            let row_btn = button(
                text(opt.to_string())
                    .size(self.text_size)
                    .color(style::INK)
                    .wrapping(text::Wrapping::None),
            )
            .padding([7, 10])
            .width(Length::Fill)
            .style(option_style(is_selected))
            .on_press(msg);
            list = list.push(row_btn);
        }

        let scroller = scrollable(list)
            .direction(scrollable::Direction::Vertical(
                scrollable::Scrollbar::new()
                    .width(6)
                    .scroller_width(6)
                    .margin(3),
            ))
            .style(style::scroll)
            .height(Length::Shrink);

        self.menu_content = container(scroller)
            .padding([6, 2])
            .width(Length::Fill)
            .max_height(self.max_height)
            .style(menu_box_style)
            .into();
    }
}

fn menu_box_style(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(style::WHITE)),
        border: Border {
            color: style::BORDER,
            width: 1.0,
            radius: 10.0.into(),
        },
        shadow: Shadow {
            color: Color {
                a: 0.10,
                ..style::INK
            },
            offset: Vector::new(0.0, 4.0),
            blur_radius: 14.0,
        },
        ..container::Style::default()
    }
}

fn option_style(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => Some(style::TEAL_TINT),
            _ if selected => Some(style::TEAL_TINT),
            _ => None,
        };
        button::Style {
            background: bg.map(Background::Color),
            text_color: style::INK,
            border: Border {
                radius: 6.0.into(),
                ..Border::default()
            },
            ..button::Style::default()
        }
    }
}

impl<'a, T, Message> Widget<Message, Theme, iced::Renderer> for Picker<'a, T, Message>
where
    T: Clone + PartialEq + Display + 'a,
    Message: Clone + 'a,
{
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<State>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.trigger), Tree::new(&self.menu_content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&[&self.trigger, &self.menu_content]);
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: Length::Shrink,
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.trigger
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let over = cursor.is_over(layout.bounds());
        if state.hovered != over {
            state.hovered = over;
            shell.request_redraw();
        }
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && over
        {
            state.is_open = !state.is_open;
            shell.capture_event();
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style_ctx: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        let active = state.is_open || state.hovered;
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: if active { style::TEAL } else { style::BORDER },
                    width: 1.0,
                    radius: 9.0.into(),
                },
                ..renderer::Quad::default()
            },
            Background::Color(style::WHITE),
        );
        self.trigger.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style_ctx,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        _renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        let state = tree.state.downcast_mut::<State>();
        if !state.is_open {
            return None;
        }
        let bounds = layout.bounds() + translation;
        Some(overlay::Element::new(Box::new(MenuOverlay {
            content: &mut self.menu_content,
            tree: &mut tree.children[1],
            is_open: &mut state.is_open,
            trigger_bounds: bounds,
            viewport: *viewport,
            max_height: self.max_height,
        })))
    }
}

struct MenuOverlay<'a, 'b, Message> {
    content: &'b mut Element<'a, Message>,
    tree: &'b mut Tree,
    is_open: &'b mut bool,
    trigger_bounds: Rectangle,
    viewport: Rectangle,
    max_height: f32,
}

impl<Message> overlay::Overlay<Message, Theme, iced::Renderer> for MenuOverlay<'_, '_, Message> {
    fn layout(&mut self, renderer: &iced::Renderer, bounds: Size) -> layout::Node {
        let space_below =
            (bounds.height - (self.trigger_bounds.y + self.trigger_bounds.height) - MENU_GAP - 8.0)
                .max(0.0);
        let space_above = (self.trigger_bounds.y - MENU_GAP - 8.0).max(0.0);
        let open_above = space_below < self.max_height && space_above > space_below;
        let avail_h = if open_above { space_above } else { space_below }.min(self.max_height);

        let width = self.trigger_bounds.width.max(160.0);
        let limits = layout::Limits::new(Size::new(width, 0.0), Size::new(width, avail_h));
        let node = self
            .content
            .as_widget_mut()
            .layout(self.tree, renderer, &limits);
        let h = node.size().height;
        let y = if open_above {
            (self.trigger_bounds.y - MENU_GAP - h).max(8.0)
        } else {
            self.trigger_bounds.y + self.trigger_bounds.height + MENU_GAP
        };
        let x = self
            .trigger_bounds
            .x
            .min((bounds.width - width - 8.0).max(8.0));
        node.move_to(Point::new(x, y))
    }

    fn update(
        &mut self,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) {
        if let Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Escape),
            ..
        }) = event
        {
            *self.is_open = false;
            shell.capture_event();
            shell.request_redraw();
            return;
        }
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && !cursor.is_over(layout.bounds())
        {
            *self.is_open = false;
            if cursor.is_over(self.trigger_bounds) {
                shell.capture_event();
            }
            shell.request_redraw();
            return;
        }

        let mut msgs = Vec::new();
        let mut local_shell = Shell::new(&mut msgs);
        self.content.as_widget_mut().update(
            self.tree,
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            &mut local_shell,
            &self.viewport,
        );
        if local_shell.is_event_captured() {
            shell.capture_event();
        }
        if local_shell.is_layout_invalid() {
            shell.invalidate_layout();
        }
        if local_shell.are_widgets_invalid() {
            shell.invalidate_widgets();
        }
        shell.request_redraw_at(local_shell.redraw_request());
        if !msgs.is_empty() {
            *self.is_open = false;
            for m in msgs {
                shell.publish(m);
            }
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            self.tree,
            layout,
            cursor,
            &self.viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style_ctx: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        self.content.as_widget().draw(
            self.tree,
            renderer,
            theme,
            style_ctx,
            layout,
            cursor,
            &self.viewport,
        );
    }
}

impl<'a, T, Message> From<Picker<'a, T, Message>> for Element<'a, Message>
where
    T: Clone + PartialEq + Display + 'a,
    Message: Clone + 'a,
{
    fn from(p: Picker<'a, T, Message>) -> Self {
        Element::new(p)
    }
}
