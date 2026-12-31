//! AccessKit is instantiated only in response to a client WM_GETOBJECT.
use super::{
    Runtime, UiHandle,
    api::Event,
    controls::{Action as Cmd, Kind},
    panel::top,
};
use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId, Rect, Role,
    Toggled, Tree, TreeId, TreeUpdate,
};
use accesskit_windows::Adapter;
use std::cell::RefCell;
use windows::Win32::Foundation::*;

struct Handler(UiHandle);
impl ActionHandler for Handler {
    fn do_action(&mut self, request: ActionRequest) {
        self.0
            .post(Event::Accessible(request.action, request.target_node.0));
    }
}
impl ActivationHandler for Handler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // The caller may be reentrant. Supply the initial tree on the next message.
        self.0.post(Event::Refresh);
        None
    }
}
thread_local! {static CLIENT:RefCell<Option<(UiHandle,Option<Adapter>)>>=const{RefCell::new(None)};}
pub fn init(ui: Option<UiHandle>) {
    CLIENT.set(ui.map(|u| (u, None)))
}
pub fn get(h: HWND, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    if (l.0 as i32) < 0 && !matches!(l.0 as i32, -4 | -25) {
        return None;
    }
    CLIENT
        .with(|slot| {
            let mut guard = slot.try_borrow_mut().ok()?;
            let (ui, adapter) = guard.as_mut()?;
            if ui.hwnd != h.0 as isize {
                return None;
            }
            let a = adapter.get_or_insert_with(|| Adapter::new(h, true, Handler(ui.clone())));
            a.handle_wm_getobject(w, l, &mut Handler(ui.clone()))
        })
        .map(Into::into)
}
pub fn update(rt: &Runtime) {
    let events = CLIENT.with(|slot| {
        let mut guard = slot.try_borrow_mut().ok()?;
        let (_, Some(adapter)) = guard.as_mut()? else {
            return None;
        };
        adapter.update_if_active(|| tree(rt))
    });
    if let Some(events) = events {
        events.raise()
    }
}
pub fn focus(on: bool) {
    let events = CLIENT.with(|slot| {
        let mut guard = slot.try_borrow_mut().ok()?;
        let (_, Some(adapter)) = guard.as_mut()? else {
            return None;
        };
        adapter.update_window_focus_state(on)
    });
    if let Some(events) = events {
        events.raise()
    }
}
fn tree(rt: &Runtime) -> TreeUpdate {
    let root_id = NodeId(0);
    let mut root = Node::new(Role::Window);
    root.set_label("TinyWispr");
    root.set_language("en");
    let mut nodes = Vec::new();
    let mut focus = root_id;
    if rt.scene.max > 0. {
        root.add_action(Action::ScrollUp);
        root.add_action(Action::ScrollDown);
    }
    for (i, w) in rt.scene.items.iter().enumerate() {
        let id = NodeId(i as u64 + 1);
        let role = match w.kind {
            Kind::Wave | Kind::Rule => continue,
            Kind::Switch(_) => Role::Switch,
            Kind::Tab(_) => Role::Tab,
            Kind::Edit => Role::TextInput,
            Kind::Bar(_) => Role::ProgressIndicator,
            Kind::Title | Kind::Section => Role::Heading,
            Kind::Value if matches!(w.action, Some(Cmd::Set(_))) => Role::ComboBox,
            _ if w.action.is_some() => Role::Button,
            _ => Role::Label,
        };
        let mut n = Node::new(role);
        let action = w.action;
        let lang = match action {
            Some(Cmd::Language(j) | Cmd::Get(j) | Cmd::Remove(j) | Cmd::Stop(j)) => {
                rt.view.state.langs.get(j)
            }
            _ => None,
        };
        let label = if let Some(l) = lang {
            format!("{} {}", l.name, w.name)
        } else {
            match action {
                Some(Cmd::Copy(_)) if w.kind == Kind::Entry => format!("Copy {}", w.name),
                Some(Cmd::Retry(_)) => format!("Try again {}", w.name),
                _ => w.name.clone(),
            }
        };
        n.set_label(label);
        if !w.value.is_empty() {
            n.set_value(w.value.clone())
        }
        if w.disabled {
            n.set_disabled()
        } else if action.is_some() {
            n.add_action(Action::Focus);
            n.add_action(Action::Click);
            if rt.view.input.focus == action {
                focus = id
            }
        }
        match w.kind {
            Kind::Switch(on) => n.set_toggled(if on { Toggled::True } else { Toggled::False }),
            Kind::Tab(on) => n.set_selected(on),
            Kind::Bar(f) => n.set_numeric_value(f as f64),
            Kind::Error => n.set_live(Live::Assertive),
            _ => {}
        }
        let s = rt.scale as f64;
        let r = w.r;
        let y = r.1 + top(rt.view.page);
        n.set_bounds(Rect {
            x0: r.0 as f64 * s,
            y0: y as f64 * s,
            x1: (r.0 + r.2) as f64 * s,
            y1: (y + r.3) as f64 * s,
        });
        root.push_child(id);
        nodes.push((id, n));
    }
    nodes.insert(0, (root_id, root));
    TreeUpdate {
        tree: Some(Tree::new(root_id)),
        tree_id: TreeId::ROOT,
        nodes,
        focus,
    }
}
impl Runtime {
    pub(super) fn accessible(&mut self, action: Action, id: u64) -> windows::core::Result<()> {
        if let Some(w) = id
            .checked_sub(1)
            .and_then(|i| self.scene.items.get(i as usize))
            && let Some(a) = w.action
            && !w.disabled
        {
            self.view.input.focus = Some(a);
            if action == Action::Click || matches!(a, Cmd::Edit(_)) {
                self.activate(a)?
            }
        } else if action == Action::ScrollDown {
            self.view.scroll += 180.
        } else if action == Action::ScrollUp {
            self.view.scroll -= 180.
        }
        self.render()
    }
}
