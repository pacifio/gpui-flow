use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::edges;
use crate::store::FlowState;
use crate::types::*;

type NodeRendererFn = Box<dyn Fn(&FlowNode, &mut Window, &mut App) -> AnyElement>;

/// The top-level flow graph component.
///
/// Renders nodes as positioned divs and edges via a canvas paint layer.
pub struct FlowGraph {
    state: Entity<FlowState>,
    _state_subscription: Subscription,
    command: Option<Rc<dyn Fn(GraphCommand, &mut FlowState)>>,
    focus_handle: FocusHandle,
    handle_layout: Rc<RefCell<edges::HandleLayout>>,
    node_renderers: HashMap<SharedString, NodeRendererFn>,
    default_renderer: Option<NodeRendererFn>,
    /// Called when a new connection is completed.
    on_connect: Option<Rc<dyn Fn(&Connection, &mut FlowState)>>,
    /// Custom validation for connections. Return false to reject.
    is_valid_connection: Option<Rc<dyn Fn(&Connection, &FlowState) -> bool>>,
    /// Whether to show the default node wrapper chrome (bg, border, shadow, padding).
    show_node_chrome: bool,
    /// Background color for the canvas (default: 0xf8f8f8).
    bg_color: u32,
    /// Dot grid color (default: 0xd4d4d4).
    grid_color: u32,
    /// Background pattern style.
    bg_pattern: BackgroundPattern,
    /// Node wrapper background color.
    node_bg_color: u32,
    /// Node wrapper border color.
    node_border_color: u32,
    /// Whether we've done the initial measurement pass.
    measured: bool,
}

impl FlowGraph {
    pub fn new(state: Entity<FlowState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            _state_subscription: subscription,
            command: None,
            state,
            focus_handle: cx.focus_handle(),
            handle_layout: Default::default(),
            node_renderers: HashMap::new(),
            default_renderer: None,
            on_connect: None,
            is_valid_connection: None,
            show_node_chrome: true,
            bg_color: 0xf8f8f8,
            grid_color: 0xd4d4d4,
            bg_pattern: BackgroundPattern::Dots,
            node_bg_color: 0xffffff,
            node_border_color: 0xe2e2e2,
            measured: false,
        }
    }

    /// Register a renderer for a specific node type.
    pub fn node_renderer(
        mut self,
        node_type: impl Into<SharedString>,
        renderer: impl Fn(&FlowNode, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.node_renderers
            .insert(node_type.into(), Box::new(renderer));
        self
    }

    /// Set the default renderer for nodes without a specific type renderer.
    pub fn default_renderer(
        mut self,
        renderer: impl Fn(&FlowNode, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.default_renderer = Some(Box::new(renderer));
        self
    }

    /// Set the on_connect callback.
    pub fn on_connect(mut self, callback: impl Fn(&Connection, &mut FlowState) + 'static) -> Self {
        self.on_connect = Some(Rc::new(callback));
        self
    }

    /// Routes canvas commands to the host's document history.
    pub fn on_command(mut self, callback: impl Fn(GraphCommand, &mut FlowState) + 'static) -> Self {
        self.command = Some(Rc::new(callback));
        self
    }

    /// Hide the default node wrapper chrome (bg, border, shadow, padding).
    pub fn no_node_chrome(mut self) -> Self {
        self.show_node_chrome = false;
        self
    }

    /// Set the canvas background color.
    pub fn bg_color(mut self, color: u32) -> Self {
        self.bg_color = color;
        self
    }

    /// Set the dot grid color.
    pub fn grid_color(mut self, color: u32) -> Self {
        self.grid_color = color;
        self
    }

    /// Set the node wrapper background color.
    pub fn node_bg_color(mut self, color: u32) -> Self {
        self.node_bg_color = color;
        self
    }

    /// Set the node wrapper border color.
    pub fn node_border_color(mut self, color: u32) -> Self {
        self.node_border_color = color;
        self
    }

    /// Set the background pattern (Dots, Lines, Cross).
    pub fn bg_pattern(mut self, pattern: BackgroundPattern) -> Self {
        self.bg_pattern = pattern;
        self
    }

    /// Set custom connection validation.
    pub fn validate_connection(
        mut self,
        validator: impl Fn(&Connection, &FlowState) -> bool + 'static,
    ) -> Self {
        self.is_valid_connection = Some(Rc::new(validator));
        self
    }

    /// Render a single node using the appropriate renderer.
    fn render_node(
        &self,
        node: &FlowNode,
        viewport: &Viewport,
        is_connecting: bool,
        snap_node_id: Option<&NodeId>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if node.hidden {
            return div().into_any_element();
        }

        let (screen_x, screen_y) = viewport.flow_to_screen(node.position);

        // Choose renderer
        let content = if let Some(node_type) = &node.node_type {
            if let Some(renderer) = self.node_renderers.get(node_type) {
                renderer(node, window, cx)
            } else {
                self.render_default_node(node, window, cx)
            }
        } else {
            self.render_default_node(node, window, cx)
        };

        let node_id = node.id.clone();
        let state = self.state.clone();
        let selected = node.selected;
        let dragging = node.dragging;
        let show_chrome = self.show_node_chrome;
        let node_bg = self.node_bg_color;
        let node_border = self.node_border_color;
        let element_id: ElementId = ElementId::Name(node.id.clone());

        // Build handle dot elements (skip if not connecting to reduce overhead)
        let handle_elements = if !node.handles.is_empty() {
            self.render_handles(
                &node.handles,
                &node.id,
                &state,
                is_connecting,
                snap_node_id,
                (node_bg, node_border),
            )
        } else {
            Vec::new()
        };

        // Per-node measurement canvas: captures actual wrapper size.
        // Changed dimensions notify observers so new nodes get correct edge geometry.
        let measure_state = self.state.clone();
        let measure_node_id = node.id.clone();
        let prev_w = node.measured_width;
        let prev_h = node.measured_height;
        let measure_canvas = canvas(
            |_bounds, _window, _cx| {},
            move |bounds, _: (), _window, cx| {
                let w = bounds.size.width;
                let h = bounds.size.height;
                if prev_w != Some(w) || prev_h != Some(h) {
                    measure_state.update(cx, |state, cx| {
                        if let Some(node) = state.get_node_mut(&measure_node_id) {
                            node.measured_width = Some(w);
                            node.measured_height = Some(h);
                            cx.notify();
                        }
                    });
                }
            },
        )
        .size_full()
        .absolute();

        div()
            .id(element_id)
            .test_support()
            .role(Role::Group)
            .aria_label(node.label.clone())
            .absolute()
            .left(px(screen_x))
            .top(px(screen_y))
            // Node box styling on the wrapper so handles align to visual edges
            .when(show_chrome, |el| {
                el.bg(gpui::rgb(node_bg))
                    .border_1()
                    .border_color(gpui::rgb(node_border))
                    .rounded_lg()
                    .shadow_sm()
                    .px_4()
                    .py_2()
            })
            .cursor(if dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .when(selected, |el| {
                el.border_2().border_color(gpui::rgb(0x3b82f6))
            })
            .on_mouse_down(MouseButton::Left, {
                let node_id = node_id.clone();
                let state = state.clone();
                move |event, _window, cx| {
                    let multi = primary_modifier(&event.modifiers);
                    let mouse_pos = state.read(cx).local_point(event.position);

                    state.update(cx, |state, state_cx| {
                        state_cx.notify();
                        // Don't start node drag if we're connecting
                        if state.connecting.is_some() {
                            return;
                        }

                        // Handle selection
                        if !multi {
                            for n in &mut state.nodes {
                                n.selected = false;
                            }
                        }
                        // Z-index elevation
                        let max_z = state.nodes.iter().map(|n| n.z_index).max().unwrap_or(0);
                        if let Some(n) = state.get_node_mut(&node_id) {
                            n.selected = !n.selected || !multi;
                            if n.selected {
                                n.z_index = max_z + 1;
                            }
                        }

                        // Start drag — collect all selected nodes
                        let mut node_origins = Vec::new();
                        if let Some(n) = state.get_node(&node_id)
                            && n.selected
                            && n.draggable
                        {
                            for n in &state.nodes {
                                if n.selected && n.draggable {
                                    node_origins.push((n.id.clone(), n.position));
                                }
                            }
                        }

                        if !node_origins.is_empty() {
                            state.push_undo();
                            state.drag_state = Some(DragState {
                                origin_mouse: (mouse_pos.x.as_f32(), mouse_pos.y.as_f32()),
                                node_origins,
                            });
                            for n in &mut state.nodes {
                                if n.selected && n.draggable {
                                    n.dragging = true;
                                }
                            }
                        }
                    });
                }
            })
            .child(content)
            .child(measure_canvas)
            .children(handle_elements)
            .into_any_element()
    }

    /// Render handle dots for a node.
    fn render_handles(
        &self,
        handles: &[HandleDef],
        node_id: &NodeId,
        state: &Entity<FlowState>,
        is_connecting: bool,
        snap_node_id: Option<&NodeId>,
        colors: (u32, u32),
    ) -> Vec<AnyElement> {
        let (default_bg, default_border) = colors;
        let handle_size = 10.0;
        let half = handle_size / 2.0;
        let is_snapped_node = snap_node_id == Some(node_id);

        handles
            .iter()
            .enumerate()
            .map(|(i, handle)| {
                let node_id = node_id.clone();
                let handle_id = handle.id.clone();
                let handle_type = handle.handle_type;
                let handle_position = handle.position;
                let state = state.clone();

                // Highlight: strongly if this is the snapped target, mildly if potential target
                let is_snap_target = is_snapped_node && handle_type == HandleType::Target;
                let is_potential_target = is_connecting && handle_type == HandleType::Target;

                let (bg_color, border_color, size_mult) = if is_snap_target {
                    // Actively snapped — large blue pulse
                    (gpui::rgb(0x3b82f6), gpui::rgb(0x1d4ed8), 1.4)
                } else if is_potential_target {
                    // Valid potential target — subtle blue
                    (gpui::rgb(0x93c5fd), gpui::rgb(0x3b82f6), 1.0)
                } else {
                    (gpui::rgb(default_bg), gpui::rgb(default_border), 1.0)
                };
                let dot_size = handle_size * size_mult;

                let dot = div()
                    .w(px(dot_size))
                    .h(px(dot_size))
                    .rounded_full()
                    .bg(bg_color)
                    .border_1()
                    .border_color(border_color)
                    .cursor(CursorStyle::Crosshair)
                    .flex_shrink_0();

                let layout = self.handle_layout.clone();
                let layout_key = (node_id.clone(), i);
                let container = div()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(dot) = bounds.first() {
                            layout.borrow_mut().insert(layout_key.clone(), *dot);
                        }
                    })
                    .id(ElementId::Integer(i as u64))
                    .absolute()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(handle.is_connectable, |container| {
                        container
                            // Handle mouse down → start connection
                            .on_mouse_down(MouseButton::Left, {
                                let state = state.clone();
                                let node_id = node_id.clone();
                                let handle_id = handle_id.clone();
                                move |event, _window, cx| {
                                    let mouse_pos = state.read(cx).local_point(event.position);
                                    state.update(cx, |state, state_cx| {
                                        state_cx.notify();
                                        // Find handle center for the from_point
                                        let from_point = state
                                            .find_handle_center(
                                                &node_id,
                                                &handle_id,
                                                handle_position,
                                            )
                                            .unwrap_or((
                                                mouse_pos.x.as_f32(),
                                                mouse_pos.y.as_f32(),
                                            ));

                                        state.connecting = Some(ConnectionDraft {
                                            from_node: node_id.clone(),
                                            from_handle: handle_id.clone(),
                                            from_type: handle_type,
                                            from_position: handle_position,
                                            from_point,
                                            to_point: (mouse_pos.x.as_f32(), mouse_pos.y.as_f32()),
                                            snap_target: None,
                                        });
                                        // Prevent node drag
                                        state.drag_state = None;
                                    });
                                }
                            })
                            // Handle mouse up → complete connection if valid
                            .on_mouse_up(MouseButton::Left, {
                                let validator = self.is_valid_connection.clone();
                                let on_connect = self.on_connect.clone();
                                let state = state.clone();
                                let node_id = node_id.clone();
                                let handle_id = handle_id.clone();
                                move |_event, _window, cx| {
                                    state.update(cx, |state, state_cx| {
                                        state_cx.notify();
                                        if let Some(draft) = state.connecting.take() {
                                            // Build the connection
                                            let (source, target, source_handle, target_handle) =
                                                if draft.from_type == HandleType::Source {
                                                    (
                                                        draft.from_node.clone(),
                                                        node_id.clone(),
                                                        draft.from_handle.clone(),
                                                        handle_id.clone(),
                                                    )
                                                } else {
                                                    (
                                                        node_id.clone(),
                                                        draft.from_node.clone(),
                                                        handle_id.clone(),
                                                        draft.from_handle.clone(),
                                                    )
                                                };

                                            let connection = Connection {
                                                source,
                                                target,
                                                source_handle,
                                                target_handle,
                                            };

                                            complete_connection(
                                                state,
                                                &connection,
                                                validator.as_deref(),
                                                on_connect.as_deref(),
                                            );
                                        }
                                    });
                                }
                            })
                    });

                let container = match handle.position {
                    HandlePosition::Left => container
                        .left(px(-half))
                        .top_0()
                        .bottom_0()
                        .w(px(handle_size)),
                    HandlePosition::Right => container
                        .right(px(-half))
                        .top_0()
                        .bottom_0()
                        .w(px(handle_size)),
                    HandlePosition::Top => container
                        .top(px(-half))
                        .left_0()
                        .right_0()
                        .h(px(handle_size)),
                    HandlePosition::Bottom => container
                        .bottom(px(-half))
                        .left_0()
                        .right_0()
                        .h(px(handle_size)),
                };

                container.child(dot).into_any_element()
            })
            .collect()
    }

    /// Default node rendering — just the label content (styling is on the wrapper).
    fn render_default_node(
        &self,
        node: &FlowNode,
        _window: &mut Window,
        _cx: &mut App,
    ) -> AnyElement {
        div()
            .min_w(px(80.0))
            .text_sm()
            .text_color(gpui::rgb(0x1a1a1a))
            .child(if node.label.is_empty() {
                node.id.to_string()
            } else {
                node.label.to_string()
            })
            .into_any_element()
    }

    /// Paint the background dot grid.
    fn paint_grid(
        bounds: &Bounds<Pixels>,
        viewport: &Viewport,
        grid_color: u32,
        pattern: BackgroundPattern,
        window: &mut Window,
    ) {
        let color = gpui::rgb(grid_color);
        let spacing = 20.0 * viewport.zoom;

        if spacing < 5.0 {
            return;
        }

        let start_x = viewport.x % spacing;
        let start_y = viewport.y % spacing;
        let bw = bounds.size.width.as_f32();
        let bh = bounds.size.height.as_f32();
        let ox = bounds.origin.x;
        let oy = bounds.origin.y;

        match pattern {
            BackgroundPattern::Dots => {
                let dot_size = px(1.5 * viewport.zoom.min(1.0));
                let mut x = start_x;
                while x < bw {
                    let mut y = start_y;
                    while y < bh {
                        let dot_bounds = Bounds::new(
                            Point::new(ox + px(x) - dot_size / 2.0, oy + px(y) - dot_size / 2.0),
                            Size {
                                width: dot_size,
                                height: dot_size,
                            },
                        );
                        window.paint_quad(gpui::fill(dot_bounds, color));
                        y += spacing;
                    }
                    x += spacing;
                }
            }
            BackgroundPattern::Lines => {
                let line_w = px(0.5);
                let mut x = start_x;
                while x < bw {
                    let line = Bounds::new(
                        Point::new(ox + px(x), oy),
                        Size {
                            width: line_w,
                            height: bounds.size.height,
                        },
                    );
                    window.paint_quad(gpui::fill(line, color));
                    x += spacing;
                }
            }
            BackgroundPattern::Cross => {
                let line_w = px(0.5);
                // Vertical lines
                let mut x = start_x;
                while x < bw {
                    let line = Bounds::new(
                        Point::new(ox + px(x), oy),
                        Size {
                            width: line_w,
                            height: bounds.size.height,
                        },
                    );
                    window.paint_quad(gpui::fill(line, color));
                    x += spacing;
                }
                // Horizontal lines
                let mut y = start_y;
                while y < bh {
                    let line = Bounds::new(
                        Point::new(ox, oy + px(y)),
                        Size {
                            width: bounds.size.width,
                            height: line_w,
                        },
                    );
                    window.paint_quad(gpui::fill(line, color));
                    y += spacing;
                }
            }
        }
    }

    /// Paint a selection box rectangle.
    fn paint_selection_box(sel: &SelectionBox, origin: Point<Pixels>, window: &mut Window) {
        let x = sel.start.0.min(sel.current.0) + origin.x.as_f32();
        let y = sel.start.1.min(sel.current.1) + origin.y.as_f32();
        let w = (sel.start.0 - sel.current.0).abs();
        let h = (sel.start.1 - sel.current.1).abs();

        if w < 1.0 || h < 1.0 {
            return;
        }

        let bounds = Bounds::new(
            Point::new(px(x), px(y)),
            Size {
                width: px(w),
                height: px(h),
            },
        );

        // Semi-transparent blue fill
        window.paint_quad(fill(bounds, gpui::rgba(0x3b82f618)));

        // Blue border
        let border_color: Background = gpui::rgb(0x3b82f6).into();
        // Top
        let top = Bounds::new(
            Point::new(px(x), px(y)),
            Size {
                width: px(w),
                height: px(1.0),
            },
        );
        window.paint_quad(fill(top, border_color));
        // Bottom
        let bottom = Bounds::new(
            Point::new(px(x), px(y + h - 1.0)),
            Size {
                width: px(w),
                height: px(1.0),
            },
        );
        window.paint_quad(fill(bottom, border_color));
        // Left
        let left = Bounds::new(
            Point::new(px(x), px(y)),
            Size {
                width: px(1.0),
                height: px(h),
            },
        );
        window.paint_quad(fill(left, border_color));
        // Right
        let right = Bounds::new(
            Point::new(px(x + w - 1.0), px(y)),
            Size {
                width: px(1.0),
                height: px(h),
            },
        );
        window.paint_quad(fill(right, border_color));
    }

    /// Paint a draft connection line from handle to mouse cursor.
    fn paint_connection_draft(draft: &ConnectionDraft, origin: Point<Pixels>, window: &mut Window) {
        let color: Background = gpui::rgba(0x3b82f680).into();
        let (sx, sy) = (
            draft.from_point.0 + origin.x.as_f32(),
            draft.from_point.1 + origin.y.as_f32(),
        );
        let (tx, ty) = (
            draft.to_point.0 + origin.x.as_f32(),
            draft.to_point.1 + origin.y.as_f32(),
        );

        let mut builder = PathBuilder::stroke(px(2.0));
        builder.move_to(Point::new(px(sx), px(sy)));

        // Simple bezier toward cursor
        let dx = (tx - sx).abs() * 0.5;
        let (cx1, cy1, cx2, cy2) = match draft.from_position {
            HandlePosition::Right => (sx + dx, sy, tx - dx, ty),
            HandlePosition::Left => (sx - dx, sy, tx + dx, ty),
            HandlePosition::Bottom => (sx, sy + dx, tx, ty - dx),
            HandlePosition::Top => (sx, sy - dx, tx, ty + dx),
        };

        builder.cubic_bezier_to(
            Point::new(px(tx), px(ty)),
            Point::new(px(cx1), px(cy1)),
            Point::new(px(cx2), px(cy2)),
        );

        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    }
}

impl Render for FlowGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // On second render, edges will have correct node measurements
        // from the first render's measurement canvases.
        if !self.measured {
            self.measured = true;
            cx.notify(); // triggers one immediate re-render
        }

        let entity_id = cx.entity_id();
        let window_size = window.viewport_size();
        let win_w = window_size.width.as_f32();
        let win_h = window_size.height.as_f32();
        let cull_margin = 200.0;

        // Read state, extract what we need, then release the borrow
        let (
            viewport,
            is_panning,
            is_connecting,
            snap_node_id,
            connecting_draft,
            selection_box,
            visible_nodes,
            edge_label_elements,
        ) = {
            let state = self.state.read(cx);
            let viewport = state.viewport;
            let is_panning = state.pan_drag.is_some();
            let is_connecting = state.connecting.is_some();
            let snap_node_id = state
                .connecting
                .as_ref()
                .and_then(|d| d.snap_target.as_ref())
                .map(|t| t.node_id.clone());
            let connecting_draft = state.connecting.clone();
            let selection_box = state.selection_box;

            // Build visible node indices
            let mut visible_indices: Vec<usize> = Vec::new();
            for (i, node) in state.nodes.iter().enumerate() {
                if node.hidden {
                    continue;
                }
                let (sx, sy) = viewport.flow_to_screen(node.position);
                let nw = node.measured_width.map(|p| p.as_f32()).unwrap_or(150.0);
                let nh = node.measured_height.map(|p| p.as_f32()).unwrap_or(50.0);
                if sx + nw < -cull_margin
                    || sx > win_w + cull_margin
                    || sy + nh < -cull_margin
                    || sy > win_h + cull_margin
                {
                    continue;
                }
                visible_indices.push(i);
            }
            visible_indices.sort_by_key(|&i| state.nodes[i].z_index);

            let visible_nodes: Vec<FlowNode> = visible_indices
                .iter()
                .map(|&i| state.nodes[i].clone())
                .collect();

            // Edge labels
            let bg = self.bg_color;
            let mut edge_label_elements: Vec<AnyElement> = Vec::new();
            for edge in &state.edges {
                if let Some(ref label) = edge.label
                    && let Some((lx, ly)) = edges::compute_edge_label_position(state, edge)
                {
                    let label_color = edge.color.unwrap_or(0xb1b1b7);
                    edge_label_elements.push(
                        div()
                            .absolute()
                            .left(px(lx))
                            .top(px(ly))
                            .px_2()
                            .py_0p5()
                            .bg(gpui::rgb(bg))
                            .rounded_sm()
                            .text_xs()
                            .text_color(gpui::rgb(label_color))
                            .child(label.to_string())
                            .into_any_element(),
                    );
                }
            }

            (
                viewport,
                is_panning,
                is_connecting,
                snap_node_id,
                connecting_draft,
                selection_box,
                visible_nodes,
                edge_label_elements,
            )
        }; // state borrow ends here

        self.handle_layout = Default::default();
        let handle_layout = self.handle_layout.clone();
        // Render only visible nodes
        let mut node_elements: Vec<AnyElement> = Vec::with_capacity(visible_nodes.len());
        for node in &visible_nodes {
            node_elements.push(self.render_node(
                node,
                &viewport,
                is_connecting,
                snap_node_id.as_ref(),
                window,
                cx,
            ));
        }

        let state_for_canvas = self.state.clone();
        let viewport_for_canvas = viewport;
        let bg_color = self.bg_color;
        let grid_color = self.grid_color;
        let bg_pattern = self.bg_pattern;
        let state_for_bounds = self.state.clone();
        let state_for_scroll = self.state.clone();
        let state_for_mouse_down = self.state.clone();
        let state_for_mouse_move = self.state.clone();
        let state_for_mouse_up = self.state.clone();
        let state_for_key = self.state.clone();
        let state_for_pinch = self.state.clone();

        div()
            .id("flow-graph")
            .test_support()
            .role(Role::Group)
            .aria_label("Workflow canvas")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .relative()
            .bg(gpui::rgb(bg_color))
            .cursor(if is_panning {
                CursorStyle::ClosedHand
            } else if is_connecting {
                CursorStyle::Crosshair
            } else {
                CursorStyle::Arrow
            })
            // Background grid + edge painting layer
            .child(
                canvas(
                    move |bounds, _window, cx| {
                        state_for_bounds.update(cx, |state, cx| {
                            if state.canvas_bounds != bounds {
                                state.canvas_bounds = bounds;
                                cx.notify();
                            }
                        });
                    },
                    move |bounds, _: (), window, cx| {
                        Self::paint_grid(
                            &bounds,
                            &viewport_for_canvas,
                            grid_color,
                            bg_pattern,
                            window,
                        );
                        let state = state_for_canvas.read(cx);
                        edges::paint_edges_with_layout(state, window, &handle_layout.borrow());

                        // Paint draft connection line
                        if let Some(ref draft) = connecting_draft {
                            Self::paint_connection_draft(draft, bounds.origin, window);
                        }

                        // Paint selection box
                        if let Some(ref sel) = selection_box {
                            Self::paint_selection_box(sel, bounds.origin, window);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            // Node layer
            .children(node_elements)
            // Edge labels
            .children(edge_label_elements)
            // Mouse down on empty space → start panning, deselect, or edge selection
            .on_mouse_down(MouseButton::Left, {
                move |event, _window, cx| {
                    let mouse_pos = state_for_mouse_down.read(cx).local_point(event.position);
                    state_for_mouse_down.update(cx, |state, state_cx| {
                        state_cx.notify();
                        // If a node drag or connection was already started, skip
                        if state.drag_state.is_some() || state.connecting.is_some() {
                            return;
                        }

                        // Try edge hit testing
                        let mx = mouse_pos.x.as_f32();
                        let my = mouse_pos.y.as_f32();
                        if let Some(edge_id) = edges::hit_test_edges(state, mx, my, 5.0) {
                            if !primary_modifier(&event.modifiers) {
                                for n in &mut state.nodes {
                                    n.selected = false;
                                }
                                for e in &mut state.edges {
                                    e.selected = false;
                                }
                            }
                            if let Some(edge) = state.edges.iter_mut().find(|e| e.id == edge_id) {
                                edge.selected = true;
                            }
                            return;
                        }

                        // Shift+drag → start box selection
                        if event.modifiers.shift {
                            if !primary_modifier(&event.modifiers) {
                                for n in &mut state.nodes {
                                    n.selected = false;
                                }
                                for e in &mut state.edges {
                                    e.selected = false;
                                }
                            }
                            state.selection_box = Some(SelectionBox {
                                start: (mx, my),
                                current: (mx, my),
                            });
                            return;
                        }

                        // Deselect all nodes and edges
                        if !primary_modifier(&event.modifiers) {
                            for n in &mut state.nodes {
                                n.selected = false;
                            }
                            for e in &mut state.edges {
                                e.selected = false;
                            }
                        }

                        // Start pan drag
                        state.pan_drag = Some(PanDragState {
                            start_mouse: (mx, my),
                            start_viewport: (state.viewport.x, state.viewport.y),
                        });
                    });
                    cx.notify(entity_id);
                }
            })
            // Global mouse move → handle dragging, panning, or connecting
            .on_mouse_move({
                move |event, _window, cx| {
                    let mouse_pos = state_for_mouse_move.read(cx).local_point(event.position);
                    let mx = mouse_pos.x.as_f32();
                    let my = mouse_pos.y.as_f32();

                    let mut changed = false;

                    state_for_mouse_move.update(cx, |state, state_cx| {
                        state_cx.notify();
                        // Box selection
                        if let Some(ref mut sel) = state.selection_box {
                            sel.current = (mx, my);
                            // Select nodes whose screen bounds intersect the box
                            let (sx, sy, ex, ey) = (
                                sel.start.0.min(sel.current.0),
                                sel.start.1.min(sel.current.1),
                                sel.start.0.max(sel.current.0),
                                sel.start.1.max(sel.current.1),
                            );
                            let viewport = state.viewport;
                            for node in &mut state.nodes {
                                if node.hidden {
                                    continue;
                                }
                                let (nx, ny) = viewport.flow_to_screen(node.position);
                                let nw = node.measured_width.map(|p| p.as_f32()).unwrap_or(150.0);
                                let nh = node.measured_height.map(|p| p.as_f32()).unwrap_or(40.0);
                                // AABB intersection
                                let intersects = nx < ex && nx + nw > sx && ny < ey && ny + nh > sy;
                                node.selected = intersects;
                            }
                            changed = true;
                        }
                        // Connection dragging with snap-to-handle
                        else if state.connecting.is_some() {
                            // Clone draft to avoid borrow conflict with find_snap_target
                            let mut draft = state.connecting.clone().unwrap();
                            let snap = state.find_snap_target(&draft, mx, my);
                            if let Some(ref target) = snap {
                                draft.to_point = target.point;
                            } else {
                                draft.to_point = (mx, my);
                            }
                            draft.snap_target = snap;
                            state.connecting = Some(draft);
                            changed = true;
                        }
                        // Node dragging
                        else if let Some(ref drag) = state.drag_state {
                            let dx = (mx - drag.origin_mouse.0) / state.viewport.zoom;
                            let dy = (my - drag.origin_mouse.1) / state.viewport.zoom;

                            let origins = drag.node_origins.clone();
                            let snap = state.snap_to_grid;
                            let snap_grid = state.snap_grid;
                            for (node_id, origin) in &origins {
                                let mut new_x = origin.x + dx;
                                let mut new_y = origin.y + dy;

                                if snap {
                                    let (gx, gy) = snap_grid;
                                    new_x = (new_x / gx).round() * gx;
                                    new_y = (new_y / gy).round() * gy;
                                }

                                if let Some(node) = state.get_node_mut(node_id) {
                                    node.position = FlowPoint::new(new_x, new_y);
                                }
                            }
                            changed = true;
                        }
                        // Canvas panning
                        else if let Some(pan) = state.pan_drag {
                            state.viewport.x = pan.start_viewport.0 + (mx - pan.start_mouse.0);
                            state.viewport.y = pan.start_viewport.1 + (my - pan.start_mouse.1);
                            changed = true;
                        }
                    });

                    if changed {
                        cx.notify(entity_id);
                    }
                }
            })
            // Global mouse up → end dragging, panning, or cancel connection
            .on_mouse_up(MouseButton::Left, {
                let validator = self.is_valid_connection.clone();
                let on_connect = self.on_connect.clone();
                move |_event, _window, cx| {
                    let mut changed = false;

                    state_for_mouse_up.update(cx, |state, state_cx| {
                        state_cx.notify();
                        if state.selection_box.is_some() {
                            state.selection_box = None;
                            changed = true;
                        }
                        if let Some(draft) = state.connecting.take() {
                            if let Some(snap) = draft.snap_target {
                                // Complete the connection
                                let (source, target, source_handle, target_handle) =
                                    if draft.from_type == HandleType::Source {
                                        (
                                            draft.from_node.clone(),
                                            snap.node_id.clone(),
                                            draft.from_handle.clone(),
                                            snap.handle_id.clone(),
                                        )
                                    } else {
                                        (
                                            snap.node_id.clone(),
                                            draft.from_node.clone(),
                                            snap.handle_id.clone(),
                                            draft.from_handle.clone(),
                                        )
                                    };

                                let connection = Connection {
                                    source,
                                    target,
                                    source_handle,
                                    target_handle,
                                };

                                complete_connection(
                                    state,
                                    &connection,
                                    validator.as_deref(),
                                    on_connect.as_deref(),
                                );
                            }
                            // else: connection cancelled (no snap target)
                            changed = true;
                        }
                        if state.drag_state.is_some() {
                            state.drag_state = None;
                            for n in &mut state.nodes {
                                n.dragging = false;
                            }
                            changed = true;
                        }
                        if state.pan_drag.is_some() {
                            state.pan_drag = None;
                            changed = true;
                        }
                    });

                    if changed {
                        cx.notify(entity_id);
                    }
                }
            })
            // Keyboard shortcuts (delete, undo/redo)
            .on_key_down({
                let command_handler = self.command.clone();
                let focus = self.focus_handle.clone();
                move |event: &KeyDownEvent, window, cx| {
                    let key: &str = event.keystroke.key.as_ref();

                    // Only handle destructive keys (delete/backspace) when the
                    // flow graph itself is focused — not when a child element
                    // (like an Input inside a node) has focus.
                    let graph_focused = focus.is_focused(window);

                    if graph_focused {
                        let command = if key == "z" && primary_modifier(&event.keystroke.modifiers)
                        {
                            Some(if event.keystroke.modifiers.shift {
                                GraphCommand::Redo
                            } else {
                                GraphCommand::Undo
                            })
                        } else if key == "backspace" || key == "delete" {
                            Some(GraphCommand::DeleteSelection)
                        } else {
                            None
                        };
                        if let (Some(command), Some(handler)) = (command, &command_handler) {
                            state_for_key.update(cx, |state, cx| {
                                handler(command, state);
                                cx.notify();
                            });
                            cx.stop_propagation();
                            return;
                        }
                    }

                    // Native field editors keep their own undo history.
                    if !graph_focused {
                        return;
                    }

                    // Undo the canvas history.
                    if key == "z"
                        && primary_modifier(&event.keystroke.modifiers)
                        && !event.keystroke.modifiers.shift
                    {
                        state_for_key.update(cx, |state, state_cx| {
                            state_cx.notify();
                            state.undo();
                        });
                        cx.notify(entity_id);
                        return;
                    }
                    // Redo: Cmd+Shift+Z
                    if key == "z"
                        && primary_modifier(&event.keystroke.modifiers)
                        && event.keystroke.modifiers.shift
                    {
                        state_for_key.update(cx, |state, state_cx| {
                            state_cx.notify();
                            state.redo();
                        });
                        cx.notify(entity_id);
                        return;
                    }

                    // Select all: Cmd+A
                    if key == "a" && primary_modifier(&event.keystroke.modifiers) && graph_focused {
                        state_for_key.update(cx, |state, state_cx| {
                            state_cx.notify();
                            state.select_all();
                        });
                        cx.notify(entity_id);
                        return;
                    }

                    if (key == "backspace" || key == "delete") && graph_focused {
                        state_for_key.update(cx, |state, state_cx| {
                            state_cx.notify();
                            state.push_undo();
                            // Collect IDs of selected deletable nodes
                            let node_ids_to_remove: Vec<NodeId> = state
                                .nodes
                                .iter()
                                .filter(|n| n.selected && n.deletable)
                                .map(|n| n.id.clone())
                                .collect();

                            // Remove edges connected to deleted nodes + selected edges
                            state.edges.retain(|e| {
                                let connected_to_removed = node_ids_to_remove.contains(&e.source)
                                    || node_ids_to_remove.contains(&e.target);
                                let selected_and_deletable = e.selected && e.deletable;
                                !connected_to_removed && !selected_and_deletable
                            });

                            // Remove selected nodes
                            state.nodes.retain(|n| !node_ids_to_remove.contains(&n.id));
                            if !node_ids_to_remove.is_empty() {
                                state.rebuild_lookup();
                            }
                        });
                        cx.notify(entity_id);
                    }
                }
            })
            // Scroll to zoom / pan
            .on_scroll({
                move |event, _window, cx| {
                    let delta = event.delta.pixel_delta(px(20.0));
                    let mouse_pos = state_for_scroll.read(cx).local_point(event.position);

                    if primary_modifier(&event.modifiers) || event.modifiers.control {
                        // Zoom towards mouse
                        let zoom_delta = -delta.y.as_f32() * 0.01;
                        state_for_scroll.update(cx, |state, state_cx| {
                            state_cx.notify();
                            let old_zoom = state.viewport.zoom;
                            let new_zoom =
                                (old_zoom + zoom_delta).clamp(state.min_zoom, state.max_zoom);
                            let mx = mouse_pos.x.as_f32();
                            let my = mouse_pos.y.as_f32();
                            state.viewport.x = mx - (mx - state.viewport.x) * (new_zoom / old_zoom);
                            state.viewport.y = my - (my - state.viewport.y) * (new_zoom / old_zoom);
                            state.viewport.zoom = new_zoom;
                        });
                    } else {
                        // Pan
                        state_for_scroll.update(cx, |state, state_cx| {
                            state_cx.notify();
                            state.viewport.x += delta.x.as_f32();
                            state.viewport.y += delta.y.as_f32();
                        });
                    }

                    cx.notify(entity_id);
                }
            })
            // Pinch to zoom (macOS trackpad / Linux Wayland)
            .on_pinch({
                move |event, _window, cx| {
                    let mouse_pos = state_for_pinch.read(cx).local_point(event.position);
                    let zoom_delta = event.delta;
                    state_for_pinch.update(cx, |state, state_cx| {
                        state_cx.notify();
                        let old_zoom = state.viewport.zoom;
                        let new_zoom =
                            (old_zoom * (1.0 + zoom_delta)).clamp(state.min_zoom, state.max_zoom);
                        let mx = mouse_pos.x.as_f32();
                        let my = mouse_pos.y.as_f32();
                        state.viewport.x = mx - (mx - state.viewport.x) * (new_zoom / old_zoom);
                        state.viewport.y = my - (my - state.viewport.y) * (new_zoom / old_zoom);
                        state.viewport.zoom = new_zoom;
                    });
                    cx.notify(entity_id);
                }
            })
    }
}

fn primary_modifier(modifiers: &Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

fn complete_connection(
    state: &mut FlowState,
    connection: &Connection,
    validator: Option<&dyn Fn(&Connection, &FlowState) -> bool>,
    callback: Option<&dyn Fn(&Connection, &mut FlowState)>,
) -> bool {
    if !state.is_valid_connection(connection)
        || validator.is_some_and(|validate| !validate(connection, state))
    {
        return false;
    }
    state.push_undo();
    let edge_id: SharedString = format!("e{}-{}", connection.source, connection.target).into();
    state.add_edge_from_connection(connection, edge_id);
    if let Some(callback) = callback {
        callback(connection, state);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[::core::prelude::v1::test]
    fn embedded_canvas_keeps_pointer_and_painted_edges_in_one_coordinate_system() {
        let mut state = FlowState::new(vec![], vec![]);
        state.canvas_bounds = Bounds::new(point(px(230.), px(140.)), size(px(500.), px(600.)));
        state.viewport = Viewport {
            x: 20.,
            y: 30.,
            zoom: 2.,
        };
        let position = FlowPoint::new(100., 50.);
        let (x, y) = state.window_viewport().flow_to_screen(position);
        assert_eq!((x, y), (450., 270.));
        let local = state.local_point(point(px(x), px(y)));
        let recovered = state
            .viewport
            .screen_to_flow(local.x.as_f32(), local.y.as_f32());
        assert_eq!((recovered.x, recovered.y), (position.x, position.y));
    }
    #[::core::prelude::v1::test]
    fn validation_blocks_both_edge_creation_and_host_callbacks() {
        let mut state = FlowState::new(
            vec![FlowNode::new("a", 0., 0.), FlowNode::new("b", 200., 0.)],
            vec![],
        );
        let connection = Connection {
            source: "a".into(),
            target: "b".into(),
            source_handle: None,
            target_handle: None,
        };
        let called = Cell::new(0);
        let callback = |_: &Connection, _: &mut FlowState| called.set(called.get() + 1);
        assert!(!complete_connection(
            &mut state,
            &connection,
            Some(&|_, _| false),
            Some(&callback)
        ));
        assert!(state.edges.is_empty());
        assert_eq!(called.get(), 0);
        assert!(complete_connection(
            &mut state,
            &connection,
            Some(&|_, _| true),
            Some(&callback)
        ));
        assert_eq!(state.edges.len(), 1);
        assert_eq!(called.get(), 1);
        assert!(!complete_connection(
            &mut state,
            &connection,
            None,
            Some(&callback)
        ));
        assert_eq!(called.get(), 1);
    }
    #[::core::prelude::v1::test]
    fn host_history_can_disable_canvas_snapshots() {
        let mut state = FlowState::new(vec![FlowNode::new("a", 0., 0.)], vec![]);
        state.set_history_enabled(false);
        state.push_undo();
        state.set_nodes(vec![]);
        assert!(!state.undo());
        assert!(state.nodes.is_empty());
        state.set_history_enabled(true);
        state.push_undo();
        state.set_nodes(vec![FlowNode::new("b", 0., 0.)]);
        assert!(state.undo());
        assert!(state.nodes.is_empty());
    }
}
