use std::{
  collections::BTreeMap,
  sync::Arc,
};

use crossterm::event::KeyEvent;
use itertools::{
  Itertools,
  chain,
};
use ratatui::{
  layout::{
    Alignment,
    Constraint,
    Layout,
  },
  prelude::{
    Buffer,
    Rect,
  },
  style::Stylize,
  text::{
    Line,
    Span,
  },
  widgets::{
    Block,
    Borders,
    Clear,
    Paragraph,
    StatefulWidget,
    StatefulWidgetRef,
    Widget,
    Wrap,
  },
};
use tracexec_backend_ptrace::ptrace::RunningTracer;
use tracexec_core::{
  breakpoint::{
    BreakPoint,
    BreakPointPattern,
    BreakPointStop,
    BreakPointType,
  },
  cli::keys::{
    KeyAction,
    KeyRouter,
    TuiKeyBindings,
  },
};
use tui_prompts::{
  State,
  TextPrompt,
  TextState,
};
use tui_widget_list::ListView;

use super::{
  error_popup::InfoPopupState,
  help::{
    help_item,
    help_key,
  },
  theme::Theme,
  ui::{
    paragraph_list_builder,
    select_first_if_unset,
  },
};
use crate::action::{
  Action,
  ActivePopup,
};

struct BreakPointEntry {
  id: u32,
  breakpoint: BreakPoint,
}

impl BreakPointEntry {
  fn paragraph(&self, selected: bool, theme: &Theme) -> Paragraph<'static> {
    let space = Span::raw(" ");
    let pattern_ty = Span::styled(
      match self.breakpoint.pattern {
        BreakPointPattern::InFilename(_) => "\u{00a0}In\u{00a0}Filename\u{00a0}\u{200b}",
        BreakPointPattern::ExactFilename(_) => "\u{00a0}Exact\u{00a0}Filename\u{00a0}\u{200b}",
        BreakPointPattern::ArgvRegex(_) => "\u{00a0}Argv\u{00a0}Regex\u{00a0}\u{200b}",
      },
      theme.breakpoint_pattern_type_label,
    );
    let pattern = Span::styled(
      self.breakpoint.pattern.pattern().to_owned(),
      theme.breakpoint_pattern,
    );
    let line2 = Line::default().spans(vec![
      Span::styled(
        "\u{00a0}Condition\u{00a0}\u{200b}",
        theme.breakpoint_info_value,
      ),
      pattern_ty,
      space.clone(),
      pattern,
    ]);
    let line1 = Line::default().spans(vec![
      Span::styled(
        format!("\u{00a0}Breakpoint\u{00a0}#{}\u{00a0}\u{200b}", self.id),
        if selected {
          theme.breakpoint_title_selected
        } else {
          theme.breakpoint_title
        },
      ),
      Span::styled("\u{00a0}Type\u{00a0}\u{200b}", theme.breakpoint_info_label),
      Span::styled(
        match self.breakpoint.ty {
          BreakPointType::Once => "\u{00a0}\u{00a0}One-Time\u{00a0}\u{200b}",
          BreakPointType::Permanent => "\u{00a0}Permanent\u{00a0}\u{200b}",
        },
        theme.breakpoint_info_value,
      ),
      Span::styled("\u{00a0}On\u{00a0}\u{200b}", theme.breakpoint_info_label),
      Span::styled(
        match self.breakpoint.stop {
          BreakPointStop::SyscallEnter => "\u{00a0}Syscall\u{00a0}Enter\u{00a0}\u{200b}",
          BreakPointStop::SyscallExit => "\u{00a0}Syscall\u{00a0}\u{00a0}Exit\u{00a0}\u{200b}",
        },
        theme.breakpoint_info_value,
      ),
      if self.breakpoint.activated {
        Span::styled(
          "\u{00a0}\u{00a0}Active\u{00a0}\u{00a0}",
          theme.breakpoint_info_label_active,
        )
      } else {
        Span::styled("\u{00a0}Inactive\u{00a0}", theme.breakpoint_info_label)
      },
    ]);
    Paragraph::new(vec![line1, line2]).wrap(Wrap { trim: false })
  }
}

pub struct BreakPointManager;

pub struct BreakPointManagerState {
  // TODO: To support one-time breakpoints, we need to find a way to synchronize the breakpoints
  // between the tracer and the breakpoint manager. It's not trivial to store a LockGuard here.
  breakpoints: BTreeMap<u32, BreakPoint>,
  list_state: tui_widget_list::ListState,
  tracer: RunningTracer,
  key_bindings: Arc<TuiKeyBindings>,
  editor: Option<tui_prompts::TextState<'static>>,
  /// The stop for the currently editing breakpoint
  stop: BreakPointStop,
  // Whether to activate the breakpoint being edited
  active: bool,
  editing: Option<u32>,
  theme: &'static Theme,
}

impl BreakPointManager {
  fn help(keys: &TuiKeyBindings, theme: &Theme) -> InfoPopupState {
    InfoPopupState::info(
      "How to use Breakpoints".to_string(),
      vec![
        Line::default().spans(vec![
          "Breakpoint in tracexec is similar to breakpoints in debuggers. \
        But instead of setting breakpoint on code lines, you set breakpoints on program exec. \
        The breakpoints can be set on "
            .into(),
          "syscall-enter(right before exec)".cyan().bold(),
          " or ".into(),
          "syscall-exit(right after exec)".cyan().bold(),
          " stops. There are three kinds of breakpoint patterns now:".into(),
        ]),
        Line::default().spans(vec![
          "1. ".cyan().bold(),
          "in-filename".red().bold(),
          ": Break when the filename contains the pattern string".into(),
        ]),
        Line::default().spans(vec![
          "2. ".cyan().bold(),
          "exact-filename".red().bold(),
          ": Break when the filename is exactly the same as the pattern string".into(),
        ]),
        Line::default().spans(vec![
          "3. ".cyan().bold(),
          "argv-regex".red().bold(),
          ": Break when the argv(joined by whitespace without escaping) contains the pattern regex"
            .into(),
        ]),
        Line::default().spans(vec![
          "Press ".into(),
          help_key(keys.breakpoint_new.display(), theme),
          " to create a new breakpoint. Press ".into(),
          help_key(keys.breakpoint_edit.display(), theme),
          " when a breakpoint is selected to edit it. \
          While editing a breakpoint, the editor is shown on top of the screen. \
          The editor accepts breakpoint pattern in the following format: "
            .into(),
          "pattern-kind".red().bold().italic(),
          ":".black().bold(),
          "pattern-string".cyan().bold().italic(),
          " where the ".into(),
          "pattern-kind".red().bold().italic(),
          " is one of the three kinds mentioned above highlighted in red. \
          And do note that there's no space between the colon and the "
            .into(),
          "pattern-string".cyan().bold().italic(),
          ". To change the breakpoint stop or disable the breakpoint, please follow on screen instructions. \
          Press ".into(),
          help_key(keys.breakpoint_editor_save.display(), theme),
          " to save the breakpoint. Press ".into(),
          help_key(keys.breakpoint_editor_cancel.display(), theme),
          " to cancel the editing.".into(),
        ]),
        Line::default().spans(vec![
          "When an exec event hit a breakpoint, the corresponding process is stopped. \
          It is highlighted in the bottom of the screen and you can follow the instructions to manage stopped processes.",
        ]),
      ],
      theme,
    )
  }
}

impl BreakPointManagerState {
  pub fn new(
    tracer: RunningTracer,
    key_bindings: Arc<TuiKeyBindings>,
    theme: &'static Theme,
  ) -> Self {
    let breakpoints = tracer.get_breakpoints();
    Self {
      breakpoints,
      list_state: tui_widget_list::ListState::default(),
      tracer,
      key_bindings,
      editor: None,
      stop: BreakPointStop::SyscallExit,
      active: true,
      editing: None,
      theme,
    }
  }
}

impl BreakPointManagerState {
  pub fn cursor(&self) -> Option<(u16, u16)> {
    self.editor.as_ref().map(|editing| editing.cursor())
  }

  pub fn clear_editor(&mut self) {
    self.editor = None;
    self.editing = None;
  }

  pub fn handle_key_event(&mut self, key: KeyEvent, keys: &TuiKeyBindings) -> Option<Action> {
    let routed_key = KeyRouter::new(keys, key);
    if let Some(editor) = self.editor.as_mut() {
      if routed_key.matches(KeyAction::BreakpointEditorSave) {
        if editor.is_empty() {
          self.clear_editor();
          return None;
        }
        let pattern = match BreakPointPattern::from_editable(editor.value()) {
          Ok(pattern) => pattern,
          Err(message) => {
            return Some(Action::SetActivePopup(ActivePopup::InfoPopup(
              InfoPopupState::error(
                "Breakpoint Editor Error".to_string(),
                vec![Line::from(message)],
                self.theme,
              ),
            )));
          }
        };
        let new = BreakPoint {
          pattern,
          ty: BreakPointType::Permanent,
          activated: self.active,
          stop: self.stop,
        };
        // Finish editing
        if let Some(id) = self.editing {
          // Existing breakpoint
          self.breakpoints.insert(id, new.clone());
          self.tracer.replace_breakpoint(id, new);
        } else {
          // New Breakpoint
          let id = self.tracer.add_breakpoint(new.clone());
          self.breakpoints.insert(id, new);
        }
        self.clear_editor();
      } else if routed_key.matches(KeyAction::BreakpointEditorToggleStop) {
        self.stop.toggle();
      } else if routed_key.matches(KeyAction::BreakpointEditorToggleActive) {
        self.active = !self.active;
      } else if routed_key.matches(KeyAction::BreakpointEditorCancel) {
        self.clear_editor();
      } else {
        editor.handle_key_event(key);
      }
      return None;
    }
    if routed_key.matches(KeyAction::Help) {
      return Some(Action::SetActivePopup(ActivePopup::InfoPopup(
        BreakPointManager::help(keys, self.theme),
      )));
    }
    if routed_key.matches(KeyAction::GoBack) {
      return Some(Action::CloseBreakpointManager);
    }
    if routed_key.matches(KeyAction::NextItem) {
      self.list_state.next();
    } else if routed_key.matches(KeyAction::PrevItem) {
      self.list_state.previous();
    } else if routed_key.matches(KeyAction::BreakpointDelete) {
      if let Some((selected, id)) = self.selected_entry() {
        if selected > 0 {
          self.list_state.select(Some(selected - 1));
        } else if selected + 1 < self.breakpoints.len() {
          self.list_state.select(Some(selected));
        } else {
          self.list_state.select(None);
        }
        self.tracer.remove_breakpoint(id);
        self.breakpoints.remove(&id);
      }
    } else if routed_key.matches(KeyAction::BreakpointToggleActive) {
      let change = if let Some((id, breakpoint)) = self.selected_breakpoint_mut() {
        breakpoint.activated = !breakpoint.activated;
        Some((id, breakpoint.activated))
      } else {
        None
      };
      if let Some((id, activated)) = change {
        self.tracer.set_breakpoint(id, activated);
      }
    } else if routed_key.matches(KeyAction::BreakpointEdit) {
      if let Some((id, stop, activated, editable_pattern)) = self
        .selected_breakpoint()
        .map(|(id, b)| (id, b.stop, b.activated, b.pattern.to_editable()))
      {
        self.stop = stop;
        self.active = activated;
        self.editing = Some(id);
        let mut editor_state = TextState::new().with_value(editable_pattern);
        editor_state.move_end();
        self.editor = Some(editor_state);
      }
    } else if routed_key.matches(KeyAction::BreakpointNew) {
      self.editor = Some(TextState::new());
      self.stop = BreakPointStop::SyscallExit;
      self.active = true;
    }
    None
  }

  pub fn help(&self, keys: &TuiKeyBindings, theme: &Theme) -> impl Iterator<Item = Span<'_>> {
    chain!(
      [
        help_item!(keys.go_back.display(), "Close Mgr", theme),
        help_item!(keys.breakpoint_delete.display(), "Delete", theme),
        help_item!(keys.breakpoint_edit.display(), "Edit", theme),
        help_item!(
          keys.breakpoint_toggle_active.display(),
          "Enable/Disable",
          theme
        ),
        help_item!(
          keys.breakpoint_new.display(),
          "New\u{00a0}Breakpoint",
          theme
        ),
      ],
      if self.editor.is_some() {
        Some(help_item!(
          keys.breakpoint_editor_cancel.display(),
          "Cancel",
          theme
        ))
      } else {
        None
      }
    )
    .flatten()
  }

  fn selected_entry(&self) -> Option<(usize, u32)> {
    #[allow(clippy::unwrap_used)]
    self
      .list_state
      .selected
      .map(|i| (i, *self.breakpoints.keys().nth(i).unwrap()))
  }

  fn selected_breakpoint_mut(&mut self) -> Option<(u32, &mut BreakPoint)> {
    #[allow(clippy::unwrap_used)]
    self.list_state.selected.map(|i| {
      let id = *self.breakpoints.keys().nth(i).unwrap();
      (id, self.breakpoints.get_mut(&id).unwrap())
    })
  }

  fn selected_breakpoint(&self) -> Option<(u32, &BreakPoint)> {
    #[allow(clippy::unwrap_used)]
    self.list_state.selected.map(|i| {
      let id = *self.breakpoints.keys().nth(i).unwrap();
      (id, self.breakpoints.get(&id).unwrap())
    })
  }
}

impl StatefulWidgetRef for BreakPointManager {
  type State = BreakPointManagerState;

  fn render_ref(&self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
    let editor_area = Rect {
      x: 0,
      y: 1,
      width: buf.area.width,
      height: 1,
    };
    Clear.render(editor_area, buf);
    if let Some(ref mut editing) = state.editor {
      let toggles_area = Rect {
        x: buf.area.width.saturating_sub(39),
        y: 0,
        width: 39.min(buf.area.width),
        height: 1,
      };
      Clear.render(toggles_area, buf);
      let [stop_toggle_area, active_toggle_area] =
        Layout::horizontal([Constraint::Length(22), Constraint::Length(17)]).areas(toggles_area);
      TextPrompt::new("🐛".into()).render(editor_area, buf, editing);
      Line::default()
        .spans(help_item!(
          state.key_bindings.breakpoint_editor_toggle_stop.display(),
          match state.stop {
            BreakPointStop::SyscallEnter => "Syscall Enter", // 13 + 2 = 15
            BreakPointStop::SyscallExit => "Syscall  Exit",
          },
          state.theme
        ))
        .render(stop_toggle_area, buf);
      Line::default()
        .spans(help_item!(
          state.key_bindings.breakpoint_editor_toggle_active.display(),
          match state.active {
            true => " Active ", // 8 + 2 = 10
            false => "Inactive",
          },
          state.theme
        ))
        .render(active_toggle_area, buf);
    } else {
      let help_area = Rect {
        x: buf.area.width.saturating_sub(10),
        y: 0,
        width: 10.min(buf.area.width),
        height: 1,
      };
      Clear.render(help_area, buf);
      Line::default()
        .spans(help_item!(
          state.key_bindings.help.display(),
          "Help",
          state.theme
        ))
        .render(help_area, buf);
    }
    Clear.render(area, buf);
    let block = Block::new()
      .title(" Breakpoint Manager ")
      .borders(Borders::ALL)
      .title_alignment(Alignment::Center);
    let inner = block.inner(area);
    block.render(area, buf);
    let items = state
      .breakpoints
      .iter()
      .map(|(id, breakpoint)| BreakPointEntry {
        id: *id,
        breakpoint: breakpoint.clone(),
      })
      .collect_vec();
    let theme = state.theme;
    let builder = paragraph_list_builder(&items, theme, BreakPointEntry::paragraph);
    let list = ListView::new(builder, state.breakpoints.len());
    select_first_if_unset(&mut state.list_state, state.breakpoints.len());
    list.render(inner, buf, &mut state.list_state);
  }
}

#[cfg(test)]
mod tests {
  use std::sync::{
    Arc,
    LazyLock,
  };

  use crossterm::event::{
    KeyCode,
    KeyEvent,
    KeyModifiers,
  };
  use insta::assert_snapshot;
  use ratatui::{
    Terminal,
    backend::TestBackend,
  };
  use test_that::prelude::*;
  use tracexec_backend_ptrace::ptrace::RunningTracer;
  use tracexec_core::{
    breakpoint::{
      BreakPoint,
      BreakPointPattern,
      BreakPointStop,
      BreakPointType,
    },
    cli::keys::TuiKeyBindings,
  };

  use super::{
    BreakPointEntry,
    BreakPointManagerState,
  };
  use crate::theme::current_theme;

  static KEY_BINDINGS: LazyLock<Arc<TuiKeyBindings>> =
    LazyLock::new(|| Arc::new(TuiKeyBindings::default()));

  fn keys() -> &'static Arc<TuiKeyBindings> {
    &KEY_BINDINGS
  }

  fn make_breakpoint(pattern: &str, stop: BreakPointStop, activated: bool) -> BreakPoint {
    BreakPoint {
      pattern: BreakPointPattern::from_editable(pattern).unwrap(),
      ty: BreakPointType::Permanent,
      activated,
      stop,
    }
  }

  fn feed_text(state: &mut BreakPointManagerState, text: &str) {
    for ch in text.chars() {
      state.handle_key_event(
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
        keys().as_ref(),
      );
    }
  }

  #[test]
  fn snapshot_breakpoint_entry() {
    let entry = BreakPointEntry {
      id: 7,
      breakpoint: BreakPoint {
        pattern: BreakPointPattern::InFilename("/bin/echo".to_string()),
        ty: BreakPointType::Permanent,
        activated: true,
        stop: BreakPointStop::SyscallEnter,
      },
    };
    let paragraph = entry.paragraph(true, current_theme());
    let mut terminal = Terminal::new(TestBackend::new(70, 4)).unwrap();
    terminal
      .draw(|frame| {
        frame.render_widget(paragraph, frame.area());
      })
      .unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert_snapshot!(rendered);
  }

  #[test]
  fn snapshot_breakpoint_entry_unselected() {
    let entry = BreakPointEntry {
      id: 7,
      breakpoint: BreakPoint {
        pattern: BreakPointPattern::InFilename("/bin/echo".to_string()),
        ty: BreakPointType::Permanent,
        activated: true,
        stop: BreakPointStop::SyscallEnter,
      },
    };
    let paragraph = entry.paragraph(false, current_theme());
    let mut terminal = Terminal::new(TestBackend::new(70, 4)).unwrap();
    terminal
      .draw(|frame| {
        frame.render_widget(paragraph, frame.area());
      })
      .unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert_snapshot!(rendered);
  }

  #[test]
  fn snapshot_breakpoint_entry_inactive() {
    let entry = BreakPointEntry {
      id: 7,
      breakpoint: BreakPoint {
        pattern: BreakPointPattern::InFilename("/bin/echo".to_string()),
        ty: BreakPointType::Permanent,
        activated: false,
        stop: BreakPointStop::SyscallEnter,
      },
    };
    let paragraph = entry.paragraph(true, current_theme());
    let mut terminal = Terminal::new(TestBackend::new(70, 4)).unwrap();
    terminal
      .draw(|frame| {
        frame.render_widget(paragraph, frame.area());
      })
      .unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert_snapshot!(rendered);
  }

  #[test]
  fn snapshot_breakpoint_entry_once_type() {
    let entry = BreakPointEntry {
      id: 7,
      breakpoint: BreakPoint {
        pattern: BreakPointPattern::InFilename("/bin/echo".to_string()),
        ty: BreakPointType::Once,
        activated: true,
        stop: BreakPointStop::SyscallEnter,
      },
    };
    let paragraph = entry.paragraph(true, current_theme());
    let mut terminal = Terminal::new(TestBackend::new(70, 4)).unwrap();
    terminal
      .draw(|frame| {
        frame.render_widget(paragraph, frame.area());
      })
      .unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert_snapshot!(rendered);
  }

  #[test]
  fn snapshot_breakpoint_entry_syscall_exit() {
    let entry = BreakPointEntry {
      id: 7,
      breakpoint: BreakPoint {
        pattern: BreakPointPattern::InFilename("/bin/echo".to_string()),
        ty: BreakPointType::Permanent,
        activated: true,
        stop: BreakPointStop::SyscallExit,
      },
    };
    let paragraph = entry.paragraph(true, current_theme());
    let mut terminal = Terminal::new(TestBackend::new(70, 4)).unwrap();
    terminal
      .draw(|frame| {
        frame.render_widget(paragraph, frame.area());
      })
      .unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert_snapshot!(rendered);
  }

  #[test]
  fn snapshot_breakpoint_entry_exact_filename() {
    let entry = BreakPointEntry {
      id: 7,
      breakpoint: BreakPoint {
        pattern: BreakPointPattern::ExactFilename("/bin/echo".to_string()),
        ty: BreakPointType::Permanent,
        activated: true,
        stop: BreakPointStop::SyscallEnter,
      },
    };
    let paragraph = entry.paragraph(true, current_theme());
    let mut terminal = Terminal::new(TestBackend::new(70, 4)).unwrap();
    terminal
      .draw(|frame| {
        frame.render_widget(paragraph, frame.area());
      })
      .unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert_snapshot!(rendered);
  }

  #[test]
  fn snapshot_breakpoint_entry_argv_regex() {
    let entry = BreakPointEntry {
      id: 7,
      breakpoint: BreakPoint {
        pattern: BreakPointPattern::from_editable("argv-regex:curl.*google").unwrap(),
        ty: BreakPointType::Permanent,
        activated: true,
        stop: BreakPointStop::SyscallEnter,
      },
    };
    let paragraph = entry.paragraph(true, current_theme());
    let mut terminal = Terminal::new(TestBackend::new(70, 4)).unwrap();
    terminal
      .draw(|frame| {
        frame.render_widget(paragraph, frame.area());
      })
      .unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert_snapshot!(rendered);
  }

  #[test]
  fn test_breakpoint_manager_help() {
    let help = super::BreakPointManager::help(keys().as_ref(), current_theme());
    assert_eq!(help.title, "How to use Breakpoints");
    assert_that!(help.message, not(is_empty()));
    // Check that the help contains expected content
    let content = help
      .message
      .iter()
      .map(|line: &ratatui::text::Line| line.to_string())
      .collect::<Vec<_>>()
      .join("\n");
    assert_that!(content, contains_substring("syscall-enter"));
    assert_that!(content, contains_substring("syscall-exit"));
    assert_that!(content, contains_substring("in-filename"));
    assert_that!(content, contains_substring("exact-filename"));
    assert_that!(content, contains_substring("argv-regex"));
  }

  #[test]
  fn test_breakpoint_manager_state_new_copies_breakpoints() {
    let tracer = RunningTracer::mock();
    let id = tracer.add_breakpoint(make_breakpoint(
      "in-filename:/bin/echo",
      BreakPointStop::SyscallEnter,
      true,
    ));
    let state = BreakPointManagerState::new(tracer, keys().clone(), current_theme());
    assert_eq!(state.breakpoints.len(), 1);
    let breakpoint = state.breakpoints.get(&id).unwrap().clone();
    assert_eq!(breakpoint.pattern.to_editable(), "in-filename:/bin/echo");
    assert_eq!(breakpoint.stop, BreakPointStop::SyscallEnter);
    assert!(breakpoint.activated);
    assert!(matches!(breakpoint.ty, BreakPointType::Permanent));
  }

  #[test]
  fn test_breakpoint_manager_state_new_breakpoint_flow() {
    let tracer = RunningTracer::mock();
    let mut state = BreakPointManagerState::new(tracer.clone(), keys().clone(), current_theme());
    state.handle_key_event(
      KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
      keys().as_ref(),
    );
    feed_text(&mut state, "in-filename:/bin/echo");
    state.handle_key_event(
      KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
      keys().as_ref(),
    );
    assert_that!(state.editor, none());
    assert_eq!(state.breakpoints.len(), 1);
    let (id, breakpoint) = state.breakpoints.iter().next().unwrap();
    let breakpoint = breakpoint.clone();
    assert_eq!(breakpoint.pattern.to_editable(), "in-filename:/bin/echo");
    assert_eq!(breakpoint.stop, BreakPointStop::SyscallExit);
    assert!(breakpoint.activated);
    assert!(matches!(breakpoint.ty, BreakPointType::Permanent));
    let tracer_breakpoints = tracer.get_breakpoints();
    assert!(tracer_breakpoints.contains_key(id));
  }

  #[test]
  fn test_breakpoint_manager_state_edit_toggles_and_saves() {
    let tracer = RunningTracer::mock();
    let id = tracer.add_breakpoint(make_breakpoint(
      "in-filename:/bin/echo",
      BreakPointStop::SyscallExit,
      true,
    ));
    let mut state = BreakPointManagerState::new(tracer.clone(), keys().clone(), current_theme());
    state.list_state.select(Some(0));
    state.handle_key_event(
      KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
      keys().as_ref(),
    );
    state.handle_key_event(
      KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT),
      keys().as_ref(),
    );
    state.handle_key_event(
      KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT),
      keys().as_ref(),
    );
    state.handle_key_event(
      KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
      keys().as_ref(),
    );
    let breakpoint = state.breakpoints.get(&id).unwrap();
    assert_eq!(breakpoint.stop, BreakPointStop::SyscallEnter);
    assert!(!breakpoint.activated);
    let tracer_breakpoints = tracer.get_breakpoints();
    let tracer_breakpoint = tracer_breakpoints.get(&id).unwrap();
    assert_eq!(tracer_breakpoint.stop, BreakPointStop::SyscallEnter);
    assert!(!tracer_breakpoint.activated);
  }

  #[test]
  fn test_breakpoint_manager_state_delete_breakpoint() {
    let tracer = RunningTracer::mock();
    let id1 = tracer.add_breakpoint(make_breakpoint(
      "in-filename:/bin/echo",
      BreakPointStop::SyscallExit,
      true,
    ));
    let id2 = tracer.add_breakpoint(make_breakpoint(
      "exact-filename:/bin/sleep",
      BreakPointStop::SyscallEnter,
      true,
    ));
    let mut state = BreakPointManagerState::new(tracer.clone(), keys().clone(), current_theme());
    state.list_state.select(Some(1));
    state.handle_key_event(
      KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
      keys().as_ref(),
    );
    assert_eq!(state.breakpoints.len(), 1);
    assert!(state.breakpoints.contains_key(&id1));
    assert!(!state.breakpoints.contains_key(&id2));
    assert_eq!(state.list_state.selected, Some(0));
    let tracer_breakpoints = tracer.get_breakpoints();
    assert!(tracer_breakpoints.contains_key(&id1));
    assert!(!tracer_breakpoints.contains_key(&id2));
  }

  #[test]
  fn test_delete_first_breakpoint_selects_new_first() {
    let tracer = RunningTracer::mock();
    let id1 = tracer.add_breakpoint(make_breakpoint(
      "in-filename:/bin/echo",
      BreakPointStop::SyscallExit,
      true,
    ));
    let id2 = tracer.add_breakpoint(make_breakpoint(
      "exact-filename:/bin/sleep",
      BreakPointStop::SyscallEnter,
      true,
    ));
    let mut state = BreakPointManagerState::new(tracer, keys().clone(), current_theme());
    // Select the first item (index 0) and delete it
    state.list_state.select(Some(0));
    state.handle_key_event(
      KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
      keys().as_ref(),
    );
    assert_eq!(state.breakpoints.len(), 1);
    assert!(!state.breakpoints.contains_key(&id1));
    assert!(state.breakpoints.contains_key(&id2));
    // Selection should remain at 0 (the next item slid into position 0)
    assert_eq!(state.list_state.selected, Some(0));
  }

  #[test]
  fn test_delete_only_breakpoint_clears_selection() {
    let tracer = RunningTracer::mock();
    let id = tracer.add_breakpoint(make_breakpoint(
      "in-filename:/bin/echo",
      BreakPointStop::SyscallExit,
      true,
    ));
    let mut state = BreakPointManagerState::new(tracer, keys().clone(), current_theme());
    state.list_state.select(Some(0));
    state.handle_key_event(
      KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
      keys().as_ref(),
    );
    assert_eq!(state.breakpoints.len(), 0);
    assert!(!state.breakpoints.contains_key(&id));
    // No items left, selection should be None
    assert_eq!(state.list_state.selected, None);
  }
}
