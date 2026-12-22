use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::lcd::{LCD_HEIGHT, LCD_VISIBLE_COLS, Lcd};

// ============================================================================
// 6. T6K11/ML9801 LCD Controller Model
// ============================================================================

#[derive(Clone, Debug)]
enum LcdTransition {
    SetDisplayOn(bool),
    SetCounterMode { inc: bool, row_axis: bool },
    SetRow(u8),
    SetCol(u8),
    SetStartLine(u8),
    WritePixelByte(u8),
    ReadPixelByte,
    SetContrast(u8),
}

#[derive(Clone, Debug)]
struct LcdRef {
    ram: [[u8; 16]; 64],
    row: u8,
    col: u8,
    inc: bool,
    row_axis: bool,
    display_on: bool,
    start_line: u8,
    contrast: u8,
    last_read: Option<u8>,
}

impl LcdRef {
    fn new() -> Self {
        Self {
            ram: [[0; 16]; 64],
            row: 0,
            col: 0,
            inc: true,
            row_axis: false,
            display_on: true,
            start_line: 0,
            contrast: 39,
            last_read: None,
        }
    }

    fn step(&mut self) {
        if self.row_axis {
            self.row = if self.inc {
                (self.row + 1) & 63
            } else {
                self.row.wrapping_sub(1) & 63
            };
        } else if self.inc {
            self.col = (self.col + 1) % 20;
        } else {
            self.col = if self.col == 0 { 19 } else { self.col - 1 };
        }
    }
}

struct LcdSm;

impl ReferenceStateMachine for LcdSm {
    type State = LcdRef;
    type Transition = LcdTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(LcdRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        prop_oneof![
            1 => any::<bool>().prop_map(LcdTransition::SetDisplayOn),
            2 => (any::<bool>(), any::<bool>()).prop_map(|(inc, row_axis)| LcdTransition::SetCounterMode { inc, row_axis }),
            3 => (0u8..64).prop_map(LcdTransition::SetRow),
            3 => (0u8..32).prop_map(LcdTransition::SetCol), // includes out-of-range 20..31 to test clamping
            2 => (0u8..64).prop_map(LcdTransition::SetStartLine),
            5 => any::<u8>().prop_map(LcdTransition::WritePixelByte),
            4 => Just(LcdTransition::ReadPixelByte),
            1 => (0u8..64).prop_map(LcdTransition::SetContrast),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        state.last_read = None;
        match *transition {
            LcdTransition::SetDisplayOn(on) => state.display_on = on,
            LcdTransition::SetCounterMode { inc, row_axis } => {
                state.inc = inc;
                state.row_axis = row_axis;
            }
            LcdTransition::SetRow(r) => state.row = r & 63,
            LcdTransition::SetCol(c) => state.col = (c & 0x1F).min(19),
            LcdTransition::SetStartLine(s) => state.start_line = s & 63,
            LcdTransition::WritePixelByte(b) => {
                if state.col < 16 {
                    state.ram[state.row as usize][state.col as usize] = b;
                }
                state.step();
            }
            LcdTransition::ReadPixelByte => {
                let v = if state.col < 16 {
                    state.ram[state.row as usize][state.col as usize]
                } else {
                    0
                };
                state.step();
                state.last_read = Some(v);
            }
            LcdTransition::SetContrast(c) => state.contrast = c & 63,
        }
        state
    }
}

struct LcdSut(Lcd);

impl StateMachineTest for LcdSut {
    type SystemUnderTest = Self;
    type Reference = LcdSm;

    fn init_test(
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        Self(Lcd::new())
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        match transition {
            LcdTransition::SetDisplayOn(on) => {
                state.0.write_select(0x00);
                state.0.write_data(if on { 0x01 } else { 0x00 });
            }
            LcdTransition::SetCounterMode { inc, row_axis } => {
                state.0.write_select(0x01);
                let v = if inc { 1 } else { 0 } | if row_axis { 2 } else { 0 };
                state.0.write_data(v);
            }
            LcdTransition::SetRow(r) => {
                state.0.write_select(0x04);
                state.0.write_data(0x80 | r);
            }
            LcdTransition::SetCol(c) => {
                state.0.write_select(0x04);
                state.0.write_data(c & 0x1F);
            }
            LcdTransition::SetStartLine(s) => {
                state.0.write_select(0x05);
                state.0.write_data(0xC0 | s);
            }
            LcdTransition::WritePixelByte(b) => {
                state.0.write_select(0x07);
                state.0.write_data(b);
            }
            LcdTransition::ReadPixelByte => {
                state.0.write_select(0x07);
                let got = state.0.read_data();
                assert_eq!(Some(got), ref_state.last_read, "LCD VRAM read mismatch");
            }
            LcdTransition::SetContrast(c) => {
                state.0.write_select(0x06);
                state.0.write_data(0x80 | c);
            }
        }
        state
    }

    fn check_invariants(
        state: &Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) {
        assert_eq!(state.0.is_on(), ref_state.display_on);
        assert_eq!(
            state.0.read_status(),
            if ref_state.display_on { 0xFD } else { 0xDD }
        );
        assert_eq!(state.0.contrast(), ref_state.contrast);
        let mut fb = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        state.0.copy_packed_framebuffer(&mut fb);
        for y in 0..64 {
            let src_row = (y + ref_state.start_line as usize) & 63;
            for col in 0..16 {
                let exp = if ref_state.display_on {
                    ref_state.ram[src_row][col]
                } else {
                    0
                };
                assert_eq!(
                    fb[y * 16 + col],
                    exp,
                    "LCD framebuffer mismatch at row={y} col={col}"
                );
            }
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_lcd_controller(sequential 1..50 => LcdSut);
}
