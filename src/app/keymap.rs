//! Keys to actions, per view. Pure, so every binding is unit-tested. Text
//! entry (the `:` and `/` prompts) is handled by the prompt itself.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    Command,
    Help,
    /// `ctrl-e`: hide the header and the key grid.
    Compact,
    /// `F` in a document view: the view alone.
    Fullscreen,
    Back,
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
    /// Pulses: focus the tile to the left or right.
    Left,
    Right,
    Filter,
    // Tables
    /// Scroll the columns by one, or to the end / the start.
    ColumnsRight,
    ColumnsLeft,
    ColumnsEnd,
    ColumnsStart,
    SortName,
    SortAge,
    SortStatus,
    SortNamespace,
    SortCpu,
    SortMem,
    /// 0 is all namespaces, 1-9 the remembered ones.
    Namespace(u8),
    Enter,
    Yaml,
    Describe,
    Logs,
    /// Previous logs; on an Argo Rollout, promote it.
    PreviousLogs,
    /// `ctrl-p`: fully promote an Argo Rollout.
    PromoteFull,
    /// `a`: abort an Argo Rollout's update.
    Abort,
    Delete,
    /// Delete with a grace period of 0.
    Kill,
    /// Mark the row and move down.
    Mark,
    /// Mark from the last marked row to the cursor.
    MarkRange,
    ClearMarks,
    /// Show only rows that need attention.
    Faults,
    Edit,
    /// Shell into a pod or container, scale a workload, or sync an Argo CD
    /// Application.
    ShellOrScale,
    /// Restart a workload, drain a node, refresh an Argo CD Application, or
    /// retry an Argo Rollout.
    Restart,
    /// `R`: hard refresh an Argo CD Application.
    HardRefresh,
    /// Cordon or uncordon a node.
    Cordon,
    /// Run a cronjob now, or terminate an Argo CD Application's operation.
    Trigger,
    /// Roll a deployment back to its previous revision.
    Rollback,
    /// `b` on a PVC: browse the volume in a read-only helper pod.
    Browse,
    /// What is wrong with the object.
    Explain,
    /// `x`: how the object relates to others, as a tree.
    Xray,
    /// `space` in a tree: fold or unfold the node.
    Fold,
    /// `D`: what changed outside git in an Argo CD app's resource; in a
    /// Helm release's history, what changed between two revisions.
    Drift,
    /// `m`, `n`, `v` in a Helm release's history: the revision's manifest,
    /// notes and values.
    Manifest,
    Notes,
    Values,
    /// `a` in a Helm revision's values: the user's, or computed.
    Computed,
    /// Jump to the controller that owns the selected object.
    JumpToOwner,
    /// Copy the selected name to the clipboard; in an app's history, the
    /// deploy's compare link.
    Copy,
    /// `h`: history: an Argo CD Application's deploys; a Rollout's,
    /// Deployment's, StatefulSet's or DaemonSet's revisions; a Helm
    /// release's revisions.
    History,
    /// Forward a pod's or service's port to localhost.
    PortForward,
    /// Back, forward through the commands typed at `:`.
    HistoryBack,
    HistoryForward,
    /// The previous command, like `cd -`.
    HistoryToggle,
    // Text and logs
    Next,
    Prev,
    Wrap,
    Reveal,
    Follow,
    Timestamps,
    /// Logs: `J`, pretty-print JSON lines.
    Json,
    /// Logs: `!`, only warnings and errors.
    Severity,
    /// Logs: 0 is the tail, 1-5 a time window.
    Since(u8),
    /// Logs: `c`, all containers or the next one alone.
    Container,
    /// `L`: run a failed credential plugin with the terminal, to log in.
    Login,
    // Explain
    Events,
    Refresh,
}

fn plain(key: &KeyEvent) -> bool {
    key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

/// Bindings that work everywhere, even while typing.
pub fn global(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Action::Quit),
        _ => None,
    }
}

/// Bindings every view shares: quitting, `:`, help, moving around.
fn common(key: KeyEvent) -> Option<Action> {
    if let Some(a) = global(key) {
        return Some(a);
    }
    let ctrl = key.modifiers == KeyModifiers::CONTROL;
    let action = match key.code {
        KeyCode::Char('q') if plain(&key) => Action::Quit,
        KeyCode::Char(':') if plain(&key) => Action::Command,
        KeyCode::Char('?') if plain(&key) => Action::Help,
        KeyCode::Char('/') if plain(&key) => Action::Filter,
        KeyCode::Esc => Action::Back,
        KeyCode::Up => Action::Up,
        KeyCode::Char('k') if plain(&key) => Action::Up,
        KeyCode::Down => Action::Down,
        KeyCode::Char('j') if plain(&key) => Action::Down,
        KeyCode::PageUp => Action::PageUp,
        KeyCode::Char('b') if ctrl => Action::PageUp,
        KeyCode::PageDown => Action::PageDown,
        KeyCode::Char('f') if ctrl => Action::PageDown,
        KeyCode::Char('e') if ctrl => Action::Compact,
        KeyCode::Home => Action::Top,
        KeyCode::Char('g') if plain(&key) => Action::Top,
        KeyCode::End => Action::Bottom,
        KeyCode::Char('G') if plain(&key) => Action::Bottom,
        _ => return None,
    };
    Some(action)
}

/// Bindings in a resource table.
pub fn table(key: KeyEvent) -> Option<Action> {
    if let Some(a) = common(key) {
        return Some(a);
    }
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('d') {
        return Some(Action::Delete);
    }
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('k') {
        return Some(Action::Kill);
    }
    // Terminals send ctrl-space as NUL (crossterm: Null, or space with ctrl).
    if key.code == KeyCode::Null || (key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char(' ')) {
        return Some(Action::MarkRange);
    }
    // ctrl-\ is 0x1c, which some terminals report as ctrl-4.
    if key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Char('\\') | KeyCode::Char('4')) {
        return Some(Action::ClearMarks);
    }
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
        return Some(Action::Rollback);
    }
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('z') {
        return Some(Action::Faults);
    }
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('p') {
        return Some(Action::PromoteFull);
    }
    match (key.code, key.modifiers) {
        (KeyCode::Right, KeyModifiers::NONE) => return Some(Action::ColumnsRight),
        (KeyCode::Left, KeyModifiers::NONE) => return Some(Action::ColumnsLeft),
        (KeyCode::Right, KeyModifiers::SHIFT) => return Some(Action::ColumnsEnd),
        (KeyCode::Left, KeyModifiers::SHIFT) => return Some(Action::ColumnsStart),
        _ => {}
    }
    if !plain(&key) {
        return None;
    }
    let action = match key.code {
        KeyCode::Enter => Action::Enter,
        KeyCode::Char(' ') => Action::Mark,
        KeyCode::Char('y') => Action::Yaml,
        KeyCode::Char('d') => Action::Describe,
        KeyCode::Char('l') => Action::Logs,
        KeyCode::Char('p') => Action::PreviousLogs,
        KeyCode::Char('e') => Action::Edit,
        KeyCode::Char('s') => Action::ShellOrScale,
        KeyCode::Char('r') => Action::Restart,
        KeyCode::Char('R') => Action::HardRefresh,
        KeyCode::Char('u') => Action::Cordon,
        KeyCode::Char('t') => Action::Trigger,
        KeyCode::Char('a') => Action::Abort,
        KeyCode::Char('b') => Action::Browse,
        KeyCode::Char('X') => Action::Explain,
        KeyCode::Char('x') => Action::Xray,
        KeyCode::Char('D') => Action::Drift,
        KeyCode::Char('m') => Action::Manifest,
        KeyCode::Char('n') => Action::Notes,
        KeyCode::Char('v') => Action::Values,
        KeyCode::Char('J') => Action::JumpToOwner,
        KeyCode::Char('c') => Action::Copy,
        KeyCode::Char('h') => Action::History,
        KeyCode::Char('F') => Action::PortForward,
        KeyCode::Char('E') => Action::Events,
        KeyCode::Char('[') => Action::HistoryBack,
        KeyCode::Char(']') => Action::HistoryForward,
        KeyCode::Char('-') => Action::HistoryToggle,
        KeyCode::Char('N') => Action::SortName,
        KeyCode::Char('A') => Action::SortAge,
        KeyCode::Char('S') => Action::SortStatus,
        KeyCode::Char('P') => Action::SortNamespace,
        KeyCode::Char('C') => Action::SortCpu,
        KeyCode::Char('M') => Action::SortMem,
        KeyCode::Char('L') => Action::Login,
        KeyCode::Char(c @ '0'..='9') => Action::Namespace(c as u8 - b'0'),
        _ => return None,
    };
    Some(action)
}

/// Bindings in YAML and describe.
pub fn text(key: KeyEvent) -> Option<Action> {
    if let Some(a) = common(key) {
        return Some(a);
    }
    if !plain(&key) {
        return None;
    }
    let action = match key.code {
        KeyCode::Char('n') => Action::Next,
        KeyCode::Char('N') => Action::Prev,
        KeyCode::Char('w') => Action::Wrap,
        KeyCode::Char('x') => Action::Reveal,
        KeyCode::Char('e') => Action::Edit,
        // A Helm revision's values: the user's, or computed.
        KeyCode::Char('a') => Action::Computed,
        // A drift view's, a Helm document's: fetched again.
        KeyCode::Char('r') => Action::Refresh,
        KeyCode::Char('F') => Action::Fullscreen,
        _ => return None,
    };
    Some(action)
}

/// Bindings in a log view.
pub fn logs(key: KeyEvent) -> Option<Action> {
    if let Some(a) = common(key) {
        return Some(a);
    }
    if !plain(&key) {
        return None;
    }
    let action = match key.code {
        KeyCode::Char('f') => Action::Follow,
        KeyCode::Char('t') => Action::Timestamps,
        KeyCode::Char('J') => Action::Json,
        KeyCode::Char('w') => Action::Wrap,
        KeyCode::Char('F') => Action::Fullscreen,
        KeyCode::Char('!') => Action::Severity,
        KeyCode::Char('c') => Action::Container,
        KeyCode::Char(c @ '0'..='5') => Action::Since(c as u8 - b'0'),
        _ => return None,
    };
    Some(action)
}

/// Bindings in an explain view.
pub fn explain(key: KeyEvent) -> Option<Action> {
    if let Some(a) = common(key) {
        return Some(a);
    }
    // An Argo Rollout's: as in its table.
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('p') {
        return Some(Action::PromoteFull);
    }
    if !plain(&key) {
        return None;
    }
    let action = match key.code {
        KeyCode::Enter => Action::Enter,
        KeyCode::Char('l') => Action::Logs,
        KeyCode::Char('E') => Action::Events,
        KeyCode::Char('r') => Action::Refresh,
        // An Argo CD Application's: as in its table.
        KeyCode::Char('R') => Action::HardRefresh,
        KeyCode::Char('s') => Action::ShellOrScale,
        KeyCode::Char('t') => Action::Trigger,
        KeyCode::Char('h') => Action::History,
        // The drift of the resource a finding points at.
        KeyCode::Char('D') => Action::Drift,
        // An Argo Rollout's promote and abort; `r` (above) retries it.
        KeyCode::Char('p') => Action::PreviousLogs,
        KeyCode::Char('a') => Action::Abort,
        KeyCode::Char('w') => Action::Wrap,
        KeyCode::Char('F') => Action::Fullscreen,
        _ => return None,
    };
    Some(action)
}

/// Bindings in an Xray tree: looking only, no changes.
pub fn xray(key: KeyEvent) -> Option<Action> {
    if let Some(a) = common(key) {
        return Some(a);
    }
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('z') {
        return Some(Action::Faults);
    }
    if !plain(&key) {
        return None;
    }
    let action = match key.code {
        KeyCode::Char(' ') => Action::Fold,
        KeyCode::Enter => Action::Enter,
        KeyCode::Char('X') => Action::Explain,
        KeyCode::Char('d') => Action::Describe,
        KeyCode::Char('y') => Action::Yaml,
        KeyCode::Char('l') => Action::Logs,
        KeyCode::Char('r') => Action::Refresh,
        _ => return None,
    };
    Some(action)
}

/// Bindings in Pulses: moving between tiles and warnings, opening, reading
/// again. Looking only: no changes, and no `/`.
pub fn pulses(key: KeyEvent) -> Option<Action> {
    if plain(&key) && key.code == KeyCode::Char('/') {
        return None;
    }
    match key.code {
        KeyCode::Char('h') if plain(&key) => return Some(Action::Left),
        KeyCode::Char('l') if plain(&key) => return Some(Action::Right),
        KeyCode::Left if key.modifiers.is_empty() => return Some(Action::Left),
        KeyCode::Right if key.modifiers.is_empty() => return Some(Action::Right),
        _ => {}
    }
    if let Some(a) = common(key) {
        return Some(a);
    }
    if !plain(&key) {
        return None;
    }
    match key.code {
        KeyCode::Enter => Some(Action::Enter),
        KeyCode::Char('r') => Some(Action::Refresh),
        KeyCode::Char(c @ '0'..='9') => Some(Action::Namespace(c as u8 - b'0')),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn c(ch: char) -> KeyEvent {
        k(KeyCode::Char(ch))
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn shift(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::SHIFT)
    }

    #[test]
    fn quit_keys() {
        for map in [table, text, logs, explain] {
            assert_eq!(map(c('q')), Some(Action::Quit));
            assert_eq!(map(ctrl('c')), Some(Action::Quit));
        }
        assert_eq!(global(ctrl('c')), Some(Action::Quit));
        assert_eq!(global(c('q')), None, "q types a q in the prompt");
    }

    #[test]
    fn modified_keys_are_not_plain_ones() {
        assert_eq!(table(ctrl('q')), None);
        assert_eq!(table(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT)), None);
        assert_eq!(table(c('c')), Some(Action::Copy));
        assert_eq!(table(ctrl('c')), Some(Action::Quit));
        assert_eq!(table(ctrl('1')), None);
    }

    #[test]
    fn arrows_scroll_table_columns_and_shift_jumps() {
        let shifted = |code| KeyEvent::new(code, KeyModifiers::SHIFT);
        assert_eq!(table(k(KeyCode::Right)), Some(Action::ColumnsRight));
        assert_eq!(table(k(KeyCode::Left)), Some(Action::ColumnsLeft));
        assert_eq!(table(shifted(KeyCode::Right)), Some(Action::ColumnsEnd));
        assert_eq!(table(shifted(KeyCode::Left)), Some(Action::ColumnsStart));
        // H and L are not column keys (L logs in), and l is still logs.
        assert_eq!(table(shift('L')), Some(Action::Login));
        assert_eq!(table(c('l')), Some(Action::Logs));
        assert_eq!(text(k(KeyCode::Right)), None);
    }

    #[test]
    fn navigation_everywhere() {
        for map in [table, text, logs] {
            assert_eq!(map(c('j')), Some(Action::Down));
            assert_eq!(map(k(KeyCode::Up)), Some(Action::Up));
            assert_eq!(map(ctrl('f')), Some(Action::PageDown));
            assert_eq!(map(shift('G')), Some(Action::Bottom));
            assert_eq!(map(c(':')), Some(Action::Command));
            assert_eq!(map(c('/')), Some(Action::Filter));
            assert_eq!(map(c('?')), Some(Action::Help));
            assert_eq!(map(k(KeyCode::Esc)), Some(Action::Back));
        }
    }

    #[test]
    fn pulses_keys_move_open_and_refresh_but_change_nothing() {
        assert_eq!(pulses(c('h')), Some(Action::Left));
        assert_eq!(pulses(k(KeyCode::Left)), Some(Action::Left));
        assert_eq!(pulses(c('l')), Some(Action::Right));
        assert_eq!(pulses(k(KeyCode::Right)), Some(Action::Right));
        assert_eq!(pulses(c('j')), Some(Action::Down));
        assert_eq!(pulses(k(KeyCode::Up)), Some(Action::Up));
        assert_eq!(pulses(k(KeyCode::Enter)), Some(Action::Enter));
        assert_eq!(pulses(c('r')), Some(Action::Refresh));
        assert_eq!(pulses(c('?')), Some(Action::Help));
        assert_eq!(pulses(k(KeyCode::Esc)), Some(Action::Back));
        assert_eq!(pulses(c(':')), Some(Action::Command));
        // `/` is not used here, and nothing writes.
        assert_eq!(pulses(c('/')), None);
        // Digits switch the namespace, as in tables.
        assert_eq!(pulses(c('0')), Some(Action::Namespace(0)));
        assert_eq!(pulses(c('3')), Some(Action::Namespace(3)));
        for key in [ctrl('d'), ctrl('k'), ctrl('l'), c('e'), c('s'), c('t'), c('u'), shift('R')] {
            assert_eq!(pulses(key), None, "{key:?}");
        }
    }

    #[test]
    fn table_keys() {
        assert_eq!(table(shift('N')), Some(Action::SortName));
        assert_eq!(table(shift('A')), Some(Action::SortAge));
        assert_eq!(table(shift('S')), Some(Action::SortStatus));
        assert_eq!(table(shift('P')), Some(Action::SortNamespace));
        assert_eq!(table(shift('C')), Some(Action::SortCpu));
        assert_eq!(table(shift('M')), Some(Action::SortMem));
        // A terminal without the keyboard protocol sends the capital alone.
        assert_eq!(table(c('C')), Some(Action::SortCpu));
        assert_eq!(table(c('M')), Some(Action::SortMem));
        assert_eq!(table(c('0')), Some(Action::Namespace(0)));
        assert_eq!(table(c('7')), Some(Action::Namespace(7)));
        assert_eq!(table(k(KeyCode::Enter)), Some(Action::Enter));
        assert_eq!(table(c('y')), Some(Action::Yaml));
        assert_eq!(table(c('d')), Some(Action::Describe));
        assert_eq!(table(c('l')), Some(Action::Logs));
        assert_eq!(table(c('p')), Some(Action::PreviousLogs));
        assert_eq!(table(shift('J')), Some(Action::JumpToOwner));
        assert_eq!(table(shift('F')), Some(Action::PortForward));
        assert_eq!(logs(shift('F')), Some(Action::Fullscreen));
        assert_eq!(text(shift('F')), Some(Action::Fullscreen));
        assert_eq!(explain(shift('F')), Some(Action::Fullscreen));
        assert_eq!(text(shift('J')), None);
        assert_eq!(text(c('c')), None);
        assert_eq!(table(ctrl('d')), Some(Action::Delete));
        assert_eq!(table(ctrl('k')), Some(Action::Kill));
        assert_eq!(table(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)), Some(Action::Mark));
        assert_eq!(table(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)), Some(Action::MarkRange), "NUL");
        assert_eq!(table(ctrl(' ')), Some(Action::MarkRange));
        assert_eq!(table(ctrl('\\')), Some(Action::ClearMarks));
        assert_eq!(table(ctrl('4')), Some(Action::ClearMarks), "0x1c");
        assert_eq!(table(ctrl('z')), Some(Action::Faults), "ctrl_z_is_faults");
        assert_eq!(logs(ctrl('z')), None);
        assert_eq!(table(c('d')), Some(Action::Describe), "plain d is describe");
        assert_eq!(table(c('e')), Some(Action::Edit));
        assert_eq!(table(c('s')), Some(Action::ShellOrScale));
        assert_eq!(table(c('r')), Some(Action::Restart));
        assert_eq!(table(shift('R')), Some(Action::HardRefresh));
        assert_eq!(logs(ctrl('d')), None, "no delete from logs");
    }

    #[test]
    fn b_browses_and_ctrl_b_still_pages_up() {
        assert_eq!(table(c('b')), Some(Action::Browse));
        assert_eq!(table(ctrl('b')), Some(Action::PageUp));
        for map in [text, logs, explain, xray] {
            assert_eq!(map(c('b')), None, "only a table browses");
        }
    }

    #[test]
    fn ctrl_e_is_compact_everywhere() {
        for map in [table, text, logs, explain] {
            assert_eq!(map(ctrl('e')), Some(Action::Compact));
        }
        assert_eq!(table(c('e')), Some(Action::Edit), "plain e still edits");
    }

    #[test]
    fn history_keys() {
        assert_eq!(table(c('[')), Some(Action::HistoryBack));
        assert_eq!(table(c(']')), Some(Action::HistoryForward));
        assert_eq!(table(c('-')), Some(Action::HistoryToggle));
        assert_eq!(text(c('-')), None);
        assert_eq!(logs(c('[')), None);
    }

    #[test]
    fn explain_keys() {
        assert_eq!(table(shift('X')), Some(Action::Explain));
        assert_eq!(table(shift('E')), Some(Action::Events));
        assert_eq!(text(shift('X')), None);
        assert_eq!(explain(k(KeyCode::Enter)), Some(Action::Enter));
        assert_eq!(explain(c('l')), Some(Action::Logs));
        assert_eq!(explain(shift('E')), Some(Action::Events));
        assert_eq!(explain(c('r')), Some(Action::Refresh));
        assert_eq!(explain(shift('R')), Some(Action::HardRefresh));
        assert_eq!(explain(c('s')), Some(Action::ShellOrScale));
        assert_eq!(explain(c('t')), Some(Action::Trigger));
        assert_eq!(explain(c('w')), Some(Action::Wrap));
        assert_eq!(explain(c('j')), Some(Action::Down));
        assert_eq!(explain(c('q')), Some(Action::Quit));
        assert_eq!(explain(c('y')), None);
        assert_eq!(explain(ctrl('d')), None, "nothing to delete here");
    }

    #[test]
    fn rollout_keys() {
        for map in [table, explain] {
            assert_eq!(map(c('p')), Some(Action::PreviousLogs), "promote on a Rollout");
            assert_eq!(map(ctrl('p')), Some(Action::PromoteFull));
            assert_eq!(map(c('a')), Some(Action::Abort));
        }
        assert_eq!(table(c('r')), Some(Action::Restart));
        assert_eq!(explain(c('r')), Some(Action::Refresh));
        assert_eq!(text(ctrl('p')), None);
        assert_eq!(logs(c('a')), None);
    }

    #[test]
    fn d_is_drift_in_tables_and_explain() {
        assert_eq!(table(shift('D')), Some(Action::Drift));
        assert_eq!(explain(shift('D')), Some(Action::Drift));
        assert_eq!(text(shift('D')), None);
        assert_eq!(logs(shift('D')), None);
        assert_eq!(table(c('d')), Some(Action::Describe), "d stays describe");
        assert_eq!(text(c('r')), Some(Action::Refresh), "a drift view's refresh");
    }

    #[test]
    fn h_is_an_apps_history_in_tables_and_explain() {
        assert_eq!(table(c('h')), Some(Action::History));
        assert_eq!(explain(c('h')), Some(Action::History));
        assert_eq!(text(c('h')), None);
        assert_eq!(logs(c('h')), None);
    }

    #[test]
    fn text_and_log_keys() {
        assert_eq!(text(c('n')), Some(Action::Next));
        assert_eq!(text(shift('N')), Some(Action::Prev));
        assert_eq!(text(c('x')), Some(Action::Reveal));
        assert_eq!(text(c('w')), Some(Action::Wrap));
        assert_eq!(logs(c('f')), Some(Action::Follow));
        assert_eq!(logs(c('t')), Some(Action::Timestamps));
        assert_eq!(logs(shift('J')), Some(Action::Json));
        assert_eq!(logs(c('w')), Some(Action::Wrap));
        assert_eq!(logs(c('x')), None);
        assert_eq!(text(c('f')), None);
    }

    #[test]
    fn log_windows_and_severity() {
        assert_eq!(logs(c('0')), Some(Action::Since(0)));
        assert_eq!(logs(c('5')), Some(Action::Since(5)));
        assert_eq!(logs(c('6')), None, "only 0-5 are windows");
        assert_eq!(logs(c('!')), Some(Action::Severity));
        assert_eq!(logs(shift('!')), Some(Action::Severity), "shift is how ! is typed");
        assert_eq!(logs(c('c')), Some(Action::Container));
        assert_eq!(logs(ctrl('c')), Some(Action::Quit));
        assert_eq!(table(c('2')), Some(Action::Namespace(2)), "digits in tables stay namespaces");
        assert_eq!(text(c('2')), None);
        assert_eq!(text(c('!')), None);
    }

    #[test]
    fn x_is_xray_in_tables_and_reveal_in_text() {
        assert_eq!(table(c('x')), Some(Action::Xray));
        assert_eq!(text(c('x')), Some(Action::Reveal));
        assert_eq!(logs(c('x')), None);
        assert_eq!(explain(c('x')), None);
    }

    #[test]
    fn xray_keys_look_and_never_change() {
        assert_eq!(xray(c(' ')), Some(Action::Fold));
        assert_eq!(xray(k(KeyCode::Enter)), Some(Action::Enter));
        assert_eq!(xray(shift('X')), Some(Action::Explain));
        assert_eq!(xray(c('d')), Some(Action::Describe));
        assert_eq!(xray(c('y')), Some(Action::Yaml));
        assert_eq!(xray(c('l')), Some(Action::Logs));
        assert_eq!(xray(c('r')), Some(Action::Refresh));
        assert_eq!(xray(ctrl('z')), Some(Action::Faults));
        assert_eq!(xray(c('/')), Some(Action::Filter));
        assert_eq!(xray(k(KeyCode::Esc)), Some(Action::Back));
        for ch in ['e', 's', 'a', 'p', 't', 'u', 'x'] {
            assert_eq!(xray(c(ch)), None, "{ch}");
        }
        assert_eq!(xray(ctrl('d')), None);
        assert_eq!(xray(ctrl('k')), None);
    }
}
