//! Footer-chip hit-rect render tests.

use super::*;

/// FR-101/102: every footer hint chip records a rect whose click
/// dispatches the same action as its key.
#[test]
fn footer_chip_click_dispatches_action() {
    let mut state = fixture_state(&["a"]);
    let (_text, rects) = draw_full(&state, 120, 30);
    assert!(!rects.footer_chips.is_empty(), "no footer chips recorded");
    // Palette chip click opens the palette overlay.
    let (rect, _) = *rects
        .footer_chips
        .iter()
        .find(|(_, a)| *a == FooterAction::Palette)
        .expect("palette chip");
    click(&mut state, &rects, rect.x + rect.width / 2, rect.y);
    assert!(matches!(state.overlay, Overlay::Palette { .. }));
    // Quit chip click sets the quit flag.
    let mut state = fixture_state(&["a"]);
    let (_text, rects) = draw_full(&state, 120, 30);
    let (rect, _) = *rects
        .footer_chips
        .iter()
        .find(|(_, a)| *a == FooterAction::Quit)
        .expect("quit chip");
    click(&mut state, &rects, rect.x + rect.width / 2, rect.y);
    assert!(state.quit);
    // Clicking the footer row *between* chips hits nothing.
    let mut state = fixture_state(&["a"]);
    let (_text, rects) = draw_full(&state, 120, 30);
    let gap_x = (rects.footer.x..rects.footer.x + rects.footer.width)
        .find(|&x| rects.footer_chip_at(x, rects.footer.y).is_none())
        .expect("footer gap");
    click(&mut state, &rects, gap_x, rects.footer.y);
    assert!(!state.quit);
    assert!(matches!(state.overlay, Overlay::None));
}

/// Footer chip hit rects must align with the rendered `[key]`
/// badges: `chip_width` once overcounted by one cell per chip,
/// drifting every rect right of its visible label.
#[test]
fn footer_chip_rects_align_with_rendered_badges() {
    let state = fixture_state(&["a"]);
    let (text, rects) = draw_full(&state, 120, 30);
    let footer_y = usize::from(rects.footer.y);
    let line = text.lines().nth(footer_y).expect("footer row");
    assert!(
        !rects.footer_chips.is_empty(),
        "no footer chips recorded"
    );
    for (rect, _) in &rects.footer_chips {
        assert_eq!(
            line.as_bytes().get(usize::from(rect.x)),
            Some(&b'['),
            "chip rect at x={} does not start on a rendered badge",
            rect.x
        );
    }
    // Clicking the *visible* `[c]` badge opens the Contests overlay.
    let mut state = fixture_state(&["a"]);
    let (text, rects) = draw_full(&state, 120, 30);
    let line = text.lines().nth(usize::from(rects.footer.y)).unwrap();
    let badge = line.find("[c]").expect("contests badge");
    click(
        &mut state,
        &rects,
        u16::try_from(badge + 1).unwrap(),
        rects.footer.y,
    );
    assert!(matches!(state.overlay, Overlay::Contests { .. }));
}
