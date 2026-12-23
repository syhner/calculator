//! Casio fx-9860GII BASIC detokenizer, tokenizer, and `.g1m`/`.g2m` `PROGRAM` container helpers.
//!
//! All token mappings are derived from a single source of truth (`TOKEN_TABLE`), verified directly
//! against SH7305 fx-9860GII OS token tables and real `.g2m` calculator backups.
//!
//! Lossless round-tripping:
//! - Unknown single bytes or unknown 2-byte prefix sequences (`0x7F`, `0xF7`, `0xF9`, `0xE5`,
//!   `0xE6`, `0xE7`) detokenize to `\xHH` / `\xHH\xHH` escapes, and literal `0x5C` (`\`)
//!   detokenizes to `\\`.
//! - The tokenizer decodes `\\` and `\xHH` back to the exact raw bytes, so
//!   `tokenize(&detokenize(bytes))` is lossless for every valid Casio BASIC bytecode sequence.

use std::fmt::Write;
use std::sync::OnceLock;

/// Prefix bytes introducing a 2-byte token in Casio fx-9860GII BASIC bytecode.
pub fn is_prefix_byte(b: u8) -> bool {
    matches!(b, 0x7F | 0xF7 | 0xF9 | 0xE5 | 0xE6 | 0xE7)
}

struct TokenEntry {
    bytes: &'static [u8],
    /// Canonical representation outside `"..."` strings (empty if string-only glyph).
    code: &'static str,
    /// Optional non-ASCII representation inside `"..."` strings.
    string: Option<&'static str>,
    /// Additional accepted spellings in code mode (longest-match tokenizer).
    aliases: &'static [&'static str],
}

const fn tok(bytes: &'static [u8], code: &'static str) -> TokenEntry {
    TokenEntry {
        bytes,
        code,
        string: None,
        aliases: &[],
    }
}

const fn tok_alias(
    bytes: &'static [u8],
    code: &'static str,
    aliases: &'static [&'static str],
) -> TokenEntry {
    TokenEntry {
        bytes,
        code,
        string: None,
        aliases,
    }
}

const fn tok_sym(
    bytes: &'static [u8],
    code: &'static str,
    string: &'static str,
    aliases: &'static [&'static str],
) -> TokenEntry {
    TokenEntry {
        bytes,
        code,
        string: Some(string),
        aliases,
    }
}

const fn tok_str_only(bytes: &'static [u8], string: &'static str) -> TokenEntry {
    TokenEntry {
        bytes,
        code: "",
        string: Some(string),
        aliases: &[],
    }
}

/// Single source of truth for Casio fx-9860GII BASIC single-byte and 2-byte tokens.
static TOKEN_TABLE: &[TokenEntry] = &[
    // --- Control & relational single-byte tokens (0x0C..=0x13) ---
    tok_sym(&[0x0C], "◢", "◢", &["Disp"]),
    tok_sym(&[0x0E], "->", "→", &["→"]),
    tok_sym(&[0x0F], "ᴇ", "ᴇ", &[]),
    tok_sym(&[0x10], "<=", "≤", &["≤"]),
    tok_sym(&[0x11], "<>", "≠", &["≠", "!="]),
    tok_sym(&[0x12], ">=", "≥", &["≥"]),
    tok_sym(&[0x13], "=>", "⇒", &["⇒"]),
    // --- Math & operator single-byte tokens (0x80..=0xFE) ---
    tok(&[0x80], "Pol("),
    tok_alias(&[0x81], "sin ", &["sin"]),
    tok_alias(&[0x82], "cos ", &["cos"]),
    tok_alias(&[0x83], "tan ", &["tan"]),
    tok_alias(&[0x85], "ln ", &["ln"]),
    tok_sym(&[0x86], "√", "√", &["sqrt ", "sqrt"]),
    tok(&[0x87], "(-)"),
    tok(&[0x88], "nPr"),
    tok(&[0x89], "+"),
    tok(&[0x8A], "xnor"),
    tok(&[0x8B], "²"),
    tok(&[0x8C], "dms"),
    tok(&[0x8D], "∫("),
    tok(&[0x8E], "Mod"),
    tok_alias(&[0x91], "sin⁻¹ ", &["asin ", "asin", "sin⁻¹"]),
    tok_alias(&[0x92], "cos⁻¹ ", &["acos ", "acos", "cos⁻¹"]),
    tok_alias(&[0x93], "tan⁻¹ ", &["atan ", "atan", "tan⁻¹"]),
    tok_alias(&[0x95], "log ", &["log"]),
    tok_alias(&[0x96], "∛", &["cbrt ", "cbrt"]),
    tok_alias(&[0x97], "Abs ", &["Abs"]),
    tok(&[0x98], "nCr"),
    tok_sym(&[0x99], "-", "−", &["−"]),
    tok(&[0x9A], "xor"),
    tok(&[0x9B], "⁻¹"),
    tok_sym(&[0x9C], "°", "°", &[]),
    tok(&[0xA0], "Rec("),
    tok_alias(&[0xA1], "sinh ", &["sinh"]),
    tok_alias(&[0xA2], "cosh ", &["cosh"]),
    tok_alias(&[0xA3], "tanh ", &["tanh"]),
    tok(&[0xA5], "e^"),
    tok_alias(&[0xA6], "Int ", &["Int"]),
    tok(&[0xA8], "^"),
    tok_sym(&[0xA9], "*", "×", &["×"]),
    tok(&[0xAA], "or"),
    tok(&[0xAB], "!"),
    tok(&[0xAC], "ʳ"),
    tok(&[0xAD], "minY"),
    tok(&[0xAE], "minX"),
    tok_alias(&[0xB1], "sinh⁻¹ ", &["asinh ", "asinh", "sinh⁻¹"]),
    tok_alias(&[0xB2], "cosh⁻¹ ", &["acosh ", "acosh", "cosh⁻¹"]),
    tok_alias(&[0xB3], "tanh⁻¹ ", &["atanh ", "atanh", "tanh⁻¹"]),
    tok(&[0xB5], "10^"),
    tok_alias(&[0xB6], "Frac ", &["Frac"]),
    tok(&[0xB7], "Neg "),
    tok(&[0xB8], "x√"),
    tok_sym(&[0xB9], "/", "÷", &["÷"]),
    tok(&[0xBA], "and"),
    tok_sym(&[0xBB], "⌟", "⌟", &[]),
    tok(&[0xBC], "ᵍ"),
    tok(&[0xBD], "maxY"),
    tok(&[0xBE], "maxX"),
    tok(&[0xC0], "Ans"),
    tok_alias(&[0xC1], "Ran#", &["Ran# "]),
    tok_sym(&[0xCD], "𝑟", "𝑟", &[]),
    tok_sym(&[0xCE], "θ", "θ", &["theta"]),
    tok_sym(&[0xD0], "π", "π", &["Pi"]),
    tok(&[0xD1], "Cls"),
    tok(&[0xD3], "Rnd"),
    tok(&[0xD4], "Dec"),
    tok(&[0xD5], "Hex"),
    tok(&[0xD6], "Bin"),
    tok(&[0xD7], "Oct"),
    tok(&[0xD9], "Norm "),
    tok(&[0xDA], "Deg"),
    tok(&[0xDB], "Rad"),
    tok(&[0xDC], "Gra"),
    tok(&[0xDD], "Eng"),
    tok_alias(&[0xDE], "Intg ", &["Intg"]),
    tok(&[0xE0], "Plot "),
    tok(&[0xE1], "Line"),
    tok(&[0xE2], "Lbl "),
    tok(&[0xE3], "Fix "),
    tok(&[0xE4], "Sci "),
    tok(&[0xE8], "Dsz "),
    tok(&[0xE9], "Isz "),
    tok(&[0xEA], "Factor "),
    tok(&[0xEB], "ViewWindow "),
    tok(&[0xEC], "Goto "),
    tok(&[0xED], "Prog "),
    tok(&[0xEE], "Graph Y="),
    tok(&[0xF0], "Graph Y>"),
    tok(&[0xF1], "Graph Y<"),
    tok(&[0xF2], "Graph Y>="),
    tok(&[0xF3], "Graph Y<="),
    tok(&[0xF4], "Graph r="),
    tok(&[0xF5], "Graph(X,Y)=("),
    // --- 0x7F prefix: ViewWindow, List/Mat, Math, Logic, Getkey ---
    tok(&[0x7F, 0x00], "Xmin"),
    tok(&[0x7F, 0x01], "Xmax"),
    tok(&[0x7F, 0x02], "Xscl"),
    tok(&[0x7F, 0x04], "Ymin"),
    tok(&[0x7F, 0x05], "Ymax"),
    tok(&[0x7F, 0x06], "Yscl"),
    tok(&[0x7F, 0x08], "Tθmin"),
    tok(&[0x7F, 0x09], "Tθmax"),
    tok(&[0x7F, 0x0A], "Tθptch"),
    tok(&[0x7F, 0x0B], "Xfct"),
    tok(&[0x7F, 0x0C], "Yfct"),
    tok(&[0x7F, 0x10], "RightXmin"),
    tok(&[0x7F, 0x11], "RightXmax"),
    tok(&[0x7F, 0x12], "RightXscl"),
    tok(&[0x7F, 0x14], "RightYmin"),
    tok(&[0x7F, 0x15], "RightYmax"),
    tok(&[0x7F, 0x16], "RightYscl"),
    tok(&[0x7F, 0x20], "Max("),
    tok(&[0x7F, 0x21], "Det "),
    tok(&[0x7F, 0x22], "Arg "),
    tok(&[0x7F, 0x23], "Conjg "),
    tok(&[0x7F, 0x24], "ReP "),
    tok(&[0x7F, 0x25], "ImP "),
    tok(&[0x7F, 0x26], "d/dx("),
    tok(&[0x7F, 0x27], "d²/dx²("),
    tok(&[0x7F, 0x28], "Solve("),
    tok(&[0x7F, 0x29], "Σ("),
    tok(&[0x7F, 0x2A], "FMin("),
    tok(&[0x7F, 0x2B], "FMax("),
    tok(&[0x7F, 0x2C], "Seq("),
    tok(&[0x7F, 0x2D], "Min("),
    tok(&[0x7F, 0x2E], "Mean("),
    tok(&[0x7F, 0x2F], "Median("),
    tok(&[0x7F, 0x30], "SolveN("),
    tok_alias(&[0x7F, 0x3A], "Mod(", &["MOD("]),
    tok(&[0x7F, 0x3B], "MOD_Exp("),
    tok(&[0x7F, 0x3C], "GCD("),
    tok(&[0x7F, 0x3D], "LCM("),
    tok(&[0x7F, 0x3E], "StdDev("),
    tok(&[0x7F, 0x3F], "Variance("),
    tok(&[0x7F, 0x40], "Mat "),
    tok(&[0x7F, 0x41], "Trn "),
    tok(&[0x7F, 0x42], "*Row "),
    tok(&[0x7F, 0x43], "*Row+ "),
    tok(&[0x7F, 0x44], "Row+ "),
    tok(&[0x7F, 0x45], "Swap "),
    tok(&[0x7F, 0x46], "Dim "),
    tok(&[0x7F, 0x47], "Fill("),
    tok(&[0x7F, 0x48], "Identity "),
    tok(&[0x7F, 0x49], "Augment("),
    tok(&[0x7F, 0x4A], "List->Mat("),
    tok(&[0x7F, 0x4B], "Mat->List("),
    tok(&[0x7F, 0x4C], "Sum "),
    tok(&[0x7F, 0x4D], "Prod "),
    tok(&[0x7F, 0x4E], "Percent "),
    tok(&[0x7F, 0x4F], "Cuml "),
    tok_sym(&[0x7F, 0x50], "𝑖", "𝑖", &[]),
    tok(&[0x7F, 0x51], "List "),
    tok(&[0x7F, 0x52], "ΔList "),
    tok(&[0x7F, 0x55], "Ref "),
    tok(&[0x7F, 0x56], "Rref "),
    tok(&[0x7F, 0x6A], "List1"),
    tok(&[0x7F, 0x6B], "List2"),
    tok(&[0x7F, 0x6C], "List3"),
    tok(&[0x7F, 0x6D], "List4"),
    tok(&[0x7F, 0x6E], "List5"),
    tok(&[0x7F, 0x6F], "List6"),
    tok(&[0x7F, 0x84], "Vct "),
    tok(&[0x7F, 0x85], "logab("),
    tok(&[0x7F, 0x86], "RndFix("),
    tok(&[0x7F, 0x87], "RanInt#("),
    tok(&[0x7F, 0x88], "RanList#("),
    tok(&[0x7F, 0x89], "RanBin#("),
    tok(&[0x7F, 0x8A], "RanNorm#("),
    tok(&[0x7F, 0x8F], "Getkey"),
    tok_alias(&[0x7F, 0xB0], " And ", &["And"]),
    tok_alias(&[0x7F, 0xB1], " Or ", &["Or"]),
    tok_alias(&[0x7F, 0xB3], "Not ", &["Not"]),
    tok_alias(&[0x7F, 0xB4], " Xor ", &["Xor"]),
    tok_alias(&[0x7F, 0xBC], " Int÷ ", &[" Int/ ", "Int÷", "Int/"]),
    tok_alias(&[0x7F, 0xBD], " Rmdr ", &["Rmdr"]),
    // --- 0xF7 prefix: Control Flow, I/O, Graphics, Screen ---
    tok(&[0xF7, 0x00], "If "),
    tok_alias(&[0xF7, 0x01], "Then ", &["Then"]),
    tok_alias(&[0xF7, 0x02], "Else ", &["Else"]),
    tok(&[0xF7, 0x03], "IfEnd"),
    tok(&[0xF7, 0x04], "For "),
    tok_alias(&[0xF7, 0x05], " To ", &["To "]),
    tok_alias(&[0xF7, 0x06], " Step ", &["Step "]),
    tok(&[0xF7, 0x07], "Next"),
    tok(&[0xF7, 0x08], "While "),
    tok(&[0xF7, 0x09], "WhileEnd"),
    tok(&[0xF7, 0x0A], "Do"),
    tok(&[0xF7, 0x0B], "LpWhile "),
    tok(&[0xF7, 0x0C], "Return"),
    tok(&[0xF7, 0x0D], "Break"),
    tok(&[0xF7, 0x0E], "Stop"),
    tok(&[0xF7, 0x10], "Locate "),
    tok(&[0xF7, 0x11], "Send("),
    tok(&[0xF7, 0x12], "Receive("),
    tok(&[0xF7, 0x13], "OpenComport38k"),
    tok(&[0xF7, 0x14], "CloseComport38k"),
    tok(&[0xF7, 0x15], "Send38k "),
    tok(&[0xF7, 0x16], "Receive38k "),
    tok(&[0xF7, 0x18], "ClrText"),
    tok(&[0xF7, 0x19], "ClrGraph"),
    tok(&[0xF7, 0x1A], "ClrList "),
    tok(&[0xF7, 0x1C], "S-L-Normal"),
    tok(&[0xF7, 0x1D], "S-L-Thick"),
    tok(&[0xF7, 0x1E], "S-L-Broken"),
    tok(&[0xF7, 0x1F], "S-L-Dot"),
    tok(&[0xF7, 0x20], "DrawGraph"),
    tok(&[0xF7, 0x21], "PlotPhase "),
    tok(&[0xF7, 0x22], "DrawDyna"),
    tok(&[0xF7, 0x23], "DrawStat"),
    tok(&[0xF7, 0x2E], "DispF-Tbl"),
    tok(&[0xF7, 0x2F], "DispR-Tbl"),
    tok(&[0xF7, 0x60], "S-WindAuto"),
    tok(&[0xF7, 0x61], "S-WindMan"),
    tok(&[0xF7, 0x62], "Graph X="),
    tok(&[0xF7, 0x63], "Y=Type"),
    tok(&[0xF7, 0x64], "r=Type"),
    tok(&[0xF7, 0x65], "ParamType"),
    tok(&[0xF7, 0x67], "X=Type"),
    tok(&[0xF7, 0x70], "G-Connect"),
    tok(&[0xF7, 0x71], "G-Plot"),
    tok(&[0xF7, 0x78], "BG-None"),
    tok(&[0xF7, 0x79], "BG-Pict "),
    tok(&[0xF7, 0x7A], "GridOff"),
    tok(&[0xF7, 0x7D], "GridOn"),
    tok(&[0xF7, 0x8C], "SketchNormal "),
    tok(&[0xF7, 0x8D], "SketchThick "),
    tok(&[0xF7, 0x8E], "SketchBroken "),
    tok(&[0xF7, 0x8F], "SketchDot "),
    tok(&[0xF7, 0x93], "StoPict "),
    tok(&[0xF7, 0x94], "RclPict "),
    tok(&[0xF7, 0x95], "StoGMEM "),
    tok(&[0xF7, 0x96], "RclGMEM "),
    tok(&[0xF7, 0x97], "StoV-Win "),
    tok(&[0xF7, 0x98], "RclV-Win "),
    tok(&[0xF7, 0x9E], "Menu "),
    tok(&[0xF7, 0x9F], "RclCapt "),
    tok(&[0xF7, 0xA0], "Tangent "),
    tok(&[0xF7, 0xA1], "Normal "),
    tok(&[0xF7, 0xA2], "Inverse "),
    tok(&[0xF7, 0xA3], "Vertical "),
    tok(&[0xF7, 0xA4], "Horizontal "),
    tok(&[0xF7, 0xA5], "Text "),
    tok(&[0xF7, 0xA6], "Circle "),
    tok(&[0xF7, 0xA7], "F-Line "),
    tok(&[0xF7, 0xA8], "PlotOn "),
    tok(&[0xF7, 0xA9], "PlotOff "),
    tok(&[0xF7, 0xAA], "PlotChg "),
    tok(&[0xF7, 0xAB], "PxlOn "),
    tok(&[0xF7, 0xAC], "PxlOff "),
    tok(&[0xF7, 0xAD], "PxlChg "),
    tok(&[0xF7, 0xAF], "PxlTest("),
    tok(&[0xF7, 0xB0], "SortA("),
    tok(&[0xF7, 0xB1], "SortD("),
    tok(&[0xF7, 0xC0], "FuncOn"),
    tok(&[0xF7, 0xC1], "SimulOn"),
    tok(&[0xF7, 0xC2], "AxesOn"),
    tok(&[0xF7, 0xC3], "CoordOn"),
    tok(&[0xF7, 0xC4], "LabelOn"),
    tok(&[0xF7, 0xC5], "DerivOn"),
    tok(&[0xF7, 0xC6], "LocusOn"),
    tok(&[0xF7, 0xCC], "DrawOn"),
    tok(&[0xF7, 0xD0], "FuncOff"),
    tok(&[0xF7, 0xD1], "SimulOff"),
    tok(&[0xF7, 0xD2], "AxesOff"),
    tok(&[0xF7, 0xD3], "CoordOff"),
    tok(&[0xF7, 0xD4], "LabelOff"),
    tok(&[0xF7, 0xD5], "DerivOff"),
    tok(&[0xF7, 0xD6], "LocusOff"),
    tok(&[0xF7, 0xDC], "DrawOff"),
    // OS 2.02+ Switch/Case extensions
    tok(&[0xF7, 0xEA], "Switch "),
    tok(&[0xF7, 0xEB], "Case "),
    tok(&[0xF7, 0xEC], "Default"),
    tok(&[0xF7, 0xED], "SwitchEnd"),
    // --- 0xF9 prefix: Conversions, ClrMat, Strings, Vectors ---
    tok(&[0xF9, 0x01], "▶Dec"),
    tok(&[0xF9, 0x02], "▶Hex"),
    tok(&[0xF9, 0x03], "▶Bin"),
    tok(&[0xF9, 0x04], "▶Oct"),
    tok(&[0xF9, 0x05], "▶DMS"),
    tok(&[0xF9, 0x08], "Real"),
    tok(&[0xF9, 0x0B], "EngOn"),
    tok(&[0xF9, 0x0C], "EngOff"),
    tok(&[0xF9, 0x1C], "File "),
    tok(&[0xF9, 0x1D], "VarList "),
    tok(&[0xF9, 0x1E], "ClrMat "),
    tok(&[0xF9, 0x20], "ZoomAuto"),
    tok(&[0xF9, 0x21], "Xdot"),
    tok(&[0xF9, 0x22], "RightXdot"),
    tok(&[0xF9, 0x2C], "Graph X>"),
    tok(&[0xF9, 0x2D], "Graph X<"),
    tok(&[0xF9, 0x2E], "Graph X>="),
    tok(&[0xF9, 0x2F], "Graph X<="),
    tok(&[0xF9, 0x30], "StrJoin("),
    tok(&[0xF9, 0x31], "StrLen("),
    tok(&[0xF9, 0x32], "StrCmp("),
    tok(&[0xF9, 0x33], "StrSrc("),
    tok(&[0xF9, 0x34], "StrLeft("),
    tok(&[0xF9, 0x35], "StrRight("),
    tok(&[0xF9, 0x36], "StrMid("),
    tok_alias(&[0xF9, 0x37], "Exp>Str(", &["Exp▶Str("]),
    tok(&[0xF9, 0x38], "Exp("),
    tok(&[0xF9, 0x39], "StrUpr("),
    tok(&[0xF9, 0x3A], "StrLwr("),
    tok(&[0xF9, 0x3B], "StrInv("),
    tok(&[0xF9, 0x3C], "StrShift("),
    tok(&[0xF9, 0x3D], "StrRotate("),
    tok(&[0xF9, 0x3E], "ClrVct "),
    tok(&[0xF9, 0x3F], "Str "),
    tok(&[0xF9, 0x4A], "CrossP("),
    tok(&[0xF9, 0x4B], "DotP("),
    tok(&[0xF9, 0x5B], "Norm("),
    tok(&[0xF9, 0x5E], "UnitV("),
    tok(&[0xF9, 0x6D], "Angle("),
    // --- 0xE5 / 0xE6 prefix: Display glyphs commonly used in strings ---
    tok_str_only(&[0xE5, 0xC1], "¹"),
    tok_str_only(&[0xE5, 0xC2], "²"),
    tok_str_only(&[0xE5, 0xCC], "⁻"),
    tok_str_only(&[0xE5, 0xD0], "₀"),
    tok_str_only(&[0xE5, 0xD1], "₁"),
    tok_str_only(&[0xE5, 0xD2], "₂"),
    tok_str_only(&[0xE5, 0xD3], "₃"),
    tok_str_only(&[0xE5, 0xD4], "₄"),
    tok_str_only(&[0xE5, 0xD5], "₅"),
    tok_str_only(&[0xE5, 0xD6], "₆"),
    tok_str_only(&[0xE5, 0xD7], "₇"),
    tok_str_only(&[0xE5, 0xD8], "₈"),
    tok_str_only(&[0xE5, 0xD9], "₉"),
    tok_str_only(&[0xE6, 0x9E], "▶"),
    tok_str_only(&[0xE6, 0xD7], "│"),
];

struct LookupTables {
    code_patterns: Vec<(&'static str, &'static [u8])>,
    string_patterns: Vec<(&'static str, &'static [u8])>,
}

fn lookup_tables() -> &'static LookupTables {
    static TABLES: OnceLock<LookupTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut code_patterns: Vec<(&'static str, &'static [u8])> = Vec::new();
        let mut string_patterns: Vec<(&'static str, &'static [u8])> = Vec::new();

        for entry in TOKEN_TABLE {
            if !entry.code.is_empty() {
                code_patterns.push((entry.code, entry.bytes));
            }
            for &alias in entry.aliases {
                code_patterns.push((alias, entry.bytes));
            }
            if let Some(s) = entry.string {
                string_patterns.push((s, entry.bytes));
            }
        }

        // Longest-match first so multi-character tokens always beat shorter prefixes.
        code_patterns.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));
        string_patterns.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));

        LookupTables {
            code_patterns,
            string_patterns,
        }
    })
}

fn find_entry(seq: &[u8]) -> Option<&'static TokenEntry> {
    TOKEN_TABLE.iter().find(|e| e.bytes == seq)
}

/// ASCII bytes that belong to dedicated Casio operator tokens in code mode (outside strings)
/// or act as the escape introducer (`\`), and therefore must be escaped if encountered raw
/// outside string literals.
fn is_plain_code_ascii(b: u8) -> bool {
    (0x20..=0x7E).contains(&b) && !matches!(b, b'!' | b'*' | b'+' | b'-' | b'/' | b'\\' | b'^')
}

/// Detokenizes Casio fx-9860GII BASIC bytecode (without the 10-byte program header or trailing NUL)
/// into readable source text. Losslessly escapes unknown bytes as `\xHH`.
pub fn detokenize(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    let mut i = 0usize;
    let mut in_string = false;

    while i < bytes.len() {
        let b = bytes[i];

        if b == 0x0D {
            out.push('\n');
            in_string = false;
            i += 1;
            continue;
        }

        if b == b'"' {
            out.push('"');
            in_string = !in_string;
            i += 1;
            continue;
        }

        if is_prefix_byte(b) {
            if i + 1 < bytes.len() {
                let seq = &bytes[i..i + 2];
                if let Some(entry) = find_entry(seq) {
                    if in_string {
                        if let Some(s) = entry.string {
                            out.push_str(s);
                        } else {
                            let _ = write!(out, "\\x{:02X}\\x{:02X}", seq[0], seq[1]);
                        }
                    } else if !entry.code.is_empty() {
                        out.push_str(entry.code);
                    } else {
                        let _ = write!(out, "\\x{:02X}\\x{:02X}", seq[0], seq[1]);
                    }
                } else {
                    let _ = write!(out, "\\x{:02X}\\x{:02X}", seq[0], seq[1]);
                }
                i += 2;
            } else {
                let _ = write!(out, "\\x{:02X}", b);
                i += 1;
            }
            continue;
        }

        if in_string {
            if b == b'\\' {
                out.push_str("\\\\");
            } else if (0x20..=0x7E).contains(&b) {
                out.push(b as char);
            } else if let Some(entry) = find_entry(&[b])
                && let Some(s) = entry.string
            {
                out.push_str(s);
            } else {
                let _ = write!(out, "\\x{:02X}", b);
            }
        } else if b == b'\\' {
            out.push_str("\\\\");
        } else if let Some(entry) = find_entry(&[b])
            && !entry.code.is_empty()
        {
            out.push_str(entry.code);
        } else if is_plain_code_ascii(b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "\\x{:02X}", b);
        }

        i += 1;
    }

    out
}

fn parse_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Tokenizes Casio BASIC source text into authentic fx-9860GII bytecode (without the 10-byte
/// program header or trailing NUL). Uses longest-match over `TOKEN_TABLE` and supports `\\` and
/// `\xHH` raw byte escapes.
pub fn tokenize(source: &str) -> Result<Vec<u8>, String> {
    let tables = lookup_tables();
    let mut out = Vec::with_capacity(source.len());
    let mut rest = source;
    let mut in_string = false;
    let mut line = 1usize;
    let mut col = 1usize;

    while !rest.is_empty() {
        // Line endings (CRLF or LF -> 0x0D)
        if let Some(after) = rest.strip_prefix("\r\n") {
            out.push(0x0D);
            in_string = false;
            rest = after;
            line += 1;
            col = 1;
            continue;
        }
        if let Some(after) = rest.strip_prefix('\n') {
            out.push(0x0D);
            in_string = false;
            rest = after;
            line += 1;
            col = 1;
            continue;
        }
        if let Some(after) = rest.strip_prefix('\r') {
            out.push(0x0D);
            in_string = false;
            rest = after;
            line += 1;
            col = 1;
            continue;
        }

        // Backslash escapes (`\\` and `\xHH`)
        if let Some(after_slash) = rest.strip_prefix('\\') {
            if let Some(after) = after_slash.strip_prefix('\\') {
                out.push(b'\\');
                rest = after;
                col += 2;
                continue;
            }
            if let Some(hex_part) = after_slash
                .strip_prefix('x')
                .or_else(|| after_slash.strip_prefix('X'))
            {
                let hb = hex_part.as_bytes();
                if hb.len() >= 2
                    && let (Some(hi), Some(lo)) = (parse_hex_nibble(hb[0]), parse_hex_nibble(hb[1]))
                {
                    out.push((hi << 4) | lo);
                    rest = &hex_part[2..];
                    col += 4;
                    continue;
                }
                return Err(format!(
                    "Invalid hex escape at line {line}, column {col}: expected \\xHH."
                ));
            }
            return Err(format!(
                "Invalid escape sequence at line {line}, column {col}: use \\\\ or \\xHH."
            ));
        }

        // Quote toggles string literal mode
        if let Some(after) = rest.strip_prefix('"') {
            out.push(b'"');
            in_string = !in_string;
            rest = after;
            col += 1;
            continue;
        }

        // Tabs become spaces for convenient editing
        if let Some(after) = rest.strip_prefix('\t') {
            out.push(b' ');
            rest = after;
            col += 1;
            continue;
        }

        let patterns = if in_string {
            &tables.string_patterns
        } else {
            &tables.code_patterns
        };

        let mut matched = false;
        for &(pat, bytes) in patterns {
            if let Some(after) = rest.strip_prefix(pat) {
                out.extend_from_slice(bytes);
                col += pat.chars().count();
                rest = after;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        let ch = rest.chars().next().unwrap();
        if ch.is_ascii() && (0x20..=0x7E).contains(&(ch as u8)) {
            out.push(ch as u8);
            rest = &rest[ch.len_utf8()..];
            col += 1;
        } else {
            return Err(format!(
                "Unsupported Casio BASIC character '{}' (U+{:04X}) at line {line}, column {col}. Use \\xHH for raw bytes.",
                ch, ch as u32
            ));
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// `.g1m` / `.g2m` container parsing, inspection, building, and replacement
// ---------------------------------------------------------------------------

const G1M_HEADER_LEN: usize = 32;
const G1M_OBJ_HEADER_LEN: usize = 20;
const G1M_SUB_HEADER_LEN: usize = 24;
const PROGRAM_PREFIX_LEN: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct G1mProgramInfo {
    pub name: String,
    pub size: usize,
    pub password_protected: bool,
    pub base_mode: bool,
    pub source: String,
}

struct ParsedSubItem {
    object_type: String,
    raw_name: [u8; 8],
    decoded_name: String,
    ascii_name: String,
    sub_header_offset: usize,
    payload_offset: usize,
    payload_size: usize,
}

fn read_be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn read_be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn decode_g1m_header(data: &[u8]) -> Result<[u8; G1M_HEADER_LEN], String> {
    if data.len() < G1M_HEADER_LEN {
        return Err("Invalid .g1m/.g2m file: smaller than 32-byte header.".to_string());
    }
    let mut hdr = [0u8; G1M_HEADER_LEN];
    for (dst, &src) in hdr.iter_mut().zip(&data[..G1M_HEADER_LEN]) {
        *dst = src ^ 0xFF;
    }
    if &hdr[0..8] != b"USBPower" {
        return Err("Invalid .g1m/.g2m file: missing Casio USBPower header.".to_string());
    }
    if hdr[8] == 0xF3 {
        return Err("File is a .g1a add-in, not a .g1m/.g2m Main Memory container.".to_string());
    }
    Ok(hdr)
}

fn trim_ascii(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    bytes[..end]
        .iter()
        .map(|&b| {
            if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                ' '
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn decode_prog_name(raw_name: &[u8; 8]) -> String {
    let end = raw_name.iter().position(|&b| b == 0).unwrap_or(8);
    detokenize(&raw_name[..end])
}

fn parse_g1m_sub_items(data: &[u8]) -> Result<([u8; G1M_HEADER_LEN], Vec<ParsedSubItem>), String> {
    let hdr = decode_g1m_header(data)?;
    let declared_subs = read_be16(&hdr[0x1E..0x20]) as usize;
    let mut out = Vec::new();
    let mut off = G1M_HEADER_LEN;

    while off < data.len() && out.len() < declared_subs {
        if off + G1M_OBJ_HEADER_LEN > data.len() {
            return Err(format!("Truncated .g1m object header at offset 0x{off:X}."));
        }
        let obj_type = trim_ascii(&data[off..off + 19]);
        let sub_count = data[off + 19] as usize;
        if obj_type.is_empty() || sub_count == 0 {
            return Err(format!("Malformed .g1m object header at offset 0x{off:X}."));
        }
        off += G1M_OBJ_HEADER_LEN;

        for _ in 0..sub_count {
            if off + G1M_SUB_HEADER_LEN > data.len() {
                return Err(format!(
                    "Truncated .g1m sub-item header at offset 0x{off:X}."
                ));
            }
            let sh = &data[off..off + G1M_SUB_HEADER_LEN];
            let mut raw_name = [0u8; 8];
            raw_name.copy_from_slice(&sh[8..16]);
            let payload_size = read_be32(&sh[17..21]) as usize;
            let payload_offset = off + G1M_SUB_HEADER_LEN;
            let next_off = payload_offset
                .checked_add(payload_size)
                .ok_or_else(|| "Overflow in .g1m object payload size.".to_string())?;
            if next_off > data.len() {
                return Err(format!(
                    "Truncated .g1m payload for '{obj_type}' (declared {payload_size} bytes at 0x{payload_offset:X})."
                ));
            }

            out.push(ParsedSubItem {
                object_type: obj_type.clone(),
                decoded_name: decode_prog_name(&raw_name),
                ascii_name: trim_ascii(&raw_name),
                raw_name,
                sub_header_offset: off,
                payload_offset,
                payload_size,
            });
            off = next_off;
        }
    }

    Ok((hdr, out))
}

/// Extracts the bytecode slice from a `PROGRAM` payload (after the 10-byte password/mode header,
/// up to the first standalone `0x00` terminator, respecting 2-byte prefix tokens such as `If `
/// = `0xF7 0x00`).
fn split_program_payload(payload: &[u8]) -> (bool, bool, &[u8]) {
    if payload.len() < PROGRAM_PREFIX_LEN {
        return (false, false, payload);
    }
    let password_protected = payload[0..8].iter().any(|&b| b != 0);
    let base_mode = payload[8..10].iter().any(|&b| b != 0);
    let body = &payload[PROGRAM_PREFIX_LEN..];

    let mut i = 0usize;
    while i < body.len() {
        let b = body[i];
        if b == 0x00 {
            break;
        }
        if is_prefix_byte(b) && i + 1 < body.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    (password_protected, base_mode, &body[..i])
}

/// Builds a 4-byte-aligned `PROGRAM` payload: 10-byte prefix + bytecode + NUL terminator + 0..3 pad bytes.
fn build_program_payload(prefix: [u8; PROGRAM_PREFIX_LEN], bytecode: &[u8]) -> Vec<u8> {
    let unpadded = PROGRAM_PREFIX_LEN + bytecode.len() + 1;
    let aligned = (unpadded + 3) & !3;
    let mut payload = vec![0u8; aligned];
    payload[..PROGRAM_PREFIX_LEN].copy_from_slice(&prefix);
    payload[PROGRAM_PREFIX_LEN..PROGRAM_PREFIX_LEN + bytecode.len()].copy_from_slice(bytecode);
    payload
}

/// Normalizes and validates a new Casio BASIC program name (1..=8 uppercase ASCII chars).
pub fn normalize_program_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Program name cannot be empty.".to_string());
    }
    if trimmed.chars().count() > 8 {
        return Err(format!(
            "Program name '{trimmed}' exceeds the 8-character Casio limit."
        ));
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '@' | '$' | '.' | '~') {
            out.push(ch.to_ascii_uppercase());
        } else {
            return Err(format!(
                "Program name '{trimmed}' contains invalid character '{ch}'."
            ));
        }
    }
    Ok(out)
}

fn names_match(item: &ParsedSubItem, query: &str) -> bool {
    let q = query.trim();
    item.decoded_name.eq_ignore_ascii_case(q)
        || item.ascii_name.eq_ignore_ascii_case(q)
        || item
            .raw_name
            .split(|&b| b == 0)
            .next()
            .is_some_and(|raw| raw == q.as_bytes())
}

fn encode_g1m_header(
    mut hdr: [u8; G1M_HEADER_LEN],
    total_size: usize,
    sub_count: u16,
) -> [u8; G1M_HEADER_LEN] {
    let total_u32 = total_size as u32;
    hdr[0x0E] = total_u32.wrapping_add(0x41) as u8;
    hdr[0x0F] = 0x01;
    hdr[0x10..0x14].copy_from_slice(&total_u32.to_be_bytes());
    hdr[0x14] = total_u32.wrapping_add(0xB8) as u8;
    hdr[0x1E..0x20].copy_from_slice(&sub_count.to_be_bytes());
    for b in &mut hdr {
        *b ^= 0xFF;
    }
    hdr
}

/// Lists all `PROGRAM` items contained in a `.g1m` or `.g2m` file, including detokenized source.
pub fn g1m_list_programs(g1m: &[u8]) -> Result<Vec<G1mProgramInfo>, String> {
    let (_, items) = parse_g1m_sub_items(g1m)?;
    let mut programs = Vec::new();
    for item in items {
        if !item.object_type.eq_ignore_ascii_case("PROGRAM") {
            continue;
        }
        let payload = &g1m[item.payload_offset..item.payload_offset + item.payload_size];
        let (password_protected, base_mode, bytecode) = split_program_payload(payload);
        let source = detokenize(bytecode);
        programs.push(G1mProgramInfo {
            name: item.decoded_name,
            size: item.payload_size,
            password_protected,
            base_mode,
            source,
        });
    }
    Ok(programs)
}

/// Extracts and detokenizes a named `PROGRAM` object from a `.g1m`/`.g2m` container.
pub fn g1m_extract_program(g1m: &[u8], prog_name: &str) -> Result<String, String> {
    let (_, items) = parse_g1m_sub_items(g1m)?;
    let item = items
        .iter()
        .find(|it| it.object_type.eq_ignore_ascii_case("PROGRAM") && names_match(it, prog_name))
        .ok_or_else(|| format!("Program '{prog_name}' not found in .g1m/.g2m file."))?;
    let payload = &g1m[item.payload_offset..item.payload_offset + item.payload_size];
    let (_, _, bytecode) = split_program_payload(payload);
    Ok(detokenize(bytecode))
}

/// Builds a standalone Casio `.g1m` file containing a single `PROGRAM` object.
pub fn g1m_build_program(prog_name: &str, source: &str) -> Result<Vec<u8>, String> {
    let norm_name = normalize_program_name(prog_name)?;
    let bytecode = tokenize(source)?;
    let payload = build_program_payload([0u8; PROGRAM_PREFIX_LEN], &bytecode);

    let total_size = G1M_HEADER_LEN + G1M_OBJ_HEADER_LEN + G1M_SUB_HEADER_LEN + payload.len();
    let mut out = vec![0u8; total_size];

    let mut hdr = [0xFFu8; G1M_HEADER_LEN];
    hdr[0..8].copy_from_slice(b"USBPower");
    hdr[8..14].copy_from_slice(&[0x62, 0x00, 0x10, 0x00, 0x10, 0x00]);
    let encoded_hdr = encode_g1m_header(hdr, total_size, 1);
    out[..G1M_HEADER_LEN].copy_from_slice(&encoded_hdr);

    let obj = &mut out[G1M_HEADER_LEN..G1M_HEADER_LEN + G1M_OBJ_HEADER_LEN];
    obj[0..7].copy_from_slice(b"PROGRAM");
    obj[19] = 0x01; // 1 sub-item

    let sub = &mut out[G1M_HEADER_LEN + G1M_OBJ_HEADER_LEN
        ..G1M_HEADER_LEN + G1M_OBJ_HEADER_LEN + G1M_SUB_HEADER_LEN];
    sub[0..6].copy_from_slice(b"system");
    let nb = norm_name.as_bytes();
    sub[8..8 + nb.len()].copy_from_slice(nb);
    sub[16] = 0x01; // PROGRAM item flag
    sub[17..21].copy_from_slice(&(payload.len() as u32).to_be_bytes());

    let body_start = G1M_HEADER_LEN + G1M_OBJ_HEADER_LEN + G1M_SUB_HEADER_LEN;
    out[body_start..].copy_from_slice(&payload);
    Ok(out)
}

/// Replaces a named `PROGRAM` object inside an existing `.g1m`/`.g2m` container, preserving all
/// other objects, sub-items, password/base flags, and updating container lengths & checksums.
pub fn g1m_replace_program(g1m: &[u8], prog_name: &str, source: &str) -> Result<Vec<u8>, String> {
    let (hdr, items) = parse_g1m_sub_items(g1m)?;
    let target = items
        .iter()
        .find(|it| it.object_type.eq_ignore_ascii_case("PROGRAM") && names_match(it, prog_name))
        .ok_or_else(|| format!("Program '{prog_name}' not found in .g1m/.g2m file."))?;

    let bytecode = tokenize(source)?;
    let old_payload = &g1m[target.payload_offset..target.payload_offset + target.payload_size];
    let mut prefix = [0u8; PROGRAM_PREFIX_LEN];
    if old_payload.len() >= PROGRAM_PREFIX_LEN {
        prefix.copy_from_slice(&old_payload[..PROGRAM_PREFIX_LEN]);
    }
    let new_payload = build_program_payload(prefix, &bytecode);

    let old_end = target.payload_offset + target.payload_size;
    let new_total = g1m.len() - target.payload_size + new_payload.len();
    let mut out = Vec::with_capacity(new_total);

    out.extend_from_slice(&g1m[..target.payload_offset]);
    out.extend_from_slice(&new_payload);
    out.extend_from_slice(&g1m[old_end..]);

    // Update target sub-item payload size
    let size_pos = target.sub_header_offset + 17;
    out[size_pos..size_pos + 4].copy_from_slice(&(new_payload.len() as u32).to_be_bytes());

    // Update 32-byte inverted container header length & control bytes
    let sub_count = read_be16(&hdr[0x1E..0x20]);
    let encoded_hdr = encode_g1m_header(hdr, out.len(), sub_count);
    out[..G1M_HEADER_LEN].copy_from_slice(&encoded_hdr);

    Ok(out)
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Serializes all `PROGRAM` items in a `.g1m`/`.g2m` file to a JSON array without external crates.
/// Returns `"[]"` if the input is not a valid `.g1m`/`.g2m` container.
pub fn g1m_list_programs_json(g1m: &[u8]) -> String {
    let Ok(programs) = g1m_list_programs(g1m) else {
        return "[]".to_string();
    };
    let mut s = String::with_capacity(64 + programs.len() * 128);
    s.push('[');
    for (i, p) in programs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"name\":");
        push_json_str(&mut s, &p.name);
        let _ = write!(
            s,
            ",\"size\":{},\"password_protected\":{},\"base_mode\":{},\"source\":",
            p.size, p.password_protected, p.base_mode
        );
        push_json_str(&mut s, &p.source);
        s.push('}');
    }
    s.push(']');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fls0;
    use std::collections::HashSet;
    use std::path::Path;

    #[test]
    fn token_table_has_unique_canonical_strings_and_bytes() {
        let mut seen_bytes = HashSet::new();
        let mut seen_code = HashSet::new();
        let mut seen_str = HashSet::new();

        for entry in TOKEN_TABLE {
            assert!(
                seen_bytes.insert(entry.bytes),
                "duplicate byte sequence {:02X?} in TOKEN_TABLE",
                entry.bytes
            );
            if !entry.code.is_empty() {
                assert!(
                    seen_code.insert(entry.code),
                    "duplicate canonical code token {:?} in TOKEN_TABLE",
                    entry.code
                );
            }
            if let Some(s) = entry.string {
                assert!(
                    seen_str.insert(s),
                    "duplicate canonical string token {:?} in TOKEN_TABLE",
                    s
                );
                assert!(
                    !s.is_ascii(),
                    "string token {:?} must be non-ASCII to avoid colliding with literal text",
                    s
                );
            }
        }
    }

    #[test]
    fn exhaustive_single_and_prefixed_byte_roundtrip() {
        // Every non-prefix, non-NUL single byte round-trips in both code mode and string mode.
        for b in 1u8..=0xFF {
            if is_prefix_byte(b) {
                continue;
            }
            let src = detokenize(&[b]);
            let rt =
                tokenize(&src).unwrap_or_else(|e| panic!("code byte 0x{b:02X} ({src:?}): {e}"));
            assert_eq!(
                rt,
                vec![b],
                "code roundtrip failed for 0x{b:02X} -> {src:?}"
            );

            if b != b'"' && b != 0x0D {
                let raw = [b'"', b, b'"'];
                let s_src = detokenize(&raw);
                let s_rt = tokenize(&s_src)
                    .unwrap_or_else(|e| panic!("str byte 0x{b:02X} ({s_src:?}): {e}"));
                assert_eq!(
                    s_rt,
                    raw.to_vec(),
                    "string roundtrip failed for 0x{b:02X} -> {s_src:?}"
                );
            }
        }

        // Every 2-byte prefix sequence (6 * 256 = 1536 combinations) round-trips in both modes.
        for prefix in [0x7Fu8, 0xF7, 0xF9, 0xE5, 0xE6, 0xE7] {
            for b in 0u8..=0xFF {
                let raw = [prefix, b];
                let src = detokenize(&raw);
                let rt = tokenize(&src)
                    .unwrap_or_else(|e| panic!("code 0x{prefix:02X} 0x{b:02X} ({src:?}): {e}"));
                assert_eq!(
                    rt,
                    raw.to_vec(),
                    "code roundtrip failed for 0x{prefix:02X} 0x{b:02X} -> {src:?}"
                );

                let s_raw = [b'"', prefix, b, b'"'];
                let s_src = detokenize(&s_raw);
                let s_rt = tokenize(&s_src)
                    .unwrap_or_else(|e| panic!("str 0x{prefix:02X} 0x{b:02X} ({s_src:?}): {e}"));
                assert_eq!(
                    s_rt,
                    s_raw.to_vec(),
                    "string roundtrip failed for 0x{prefix:02X} 0x{b:02X} -> {s_src:?}"
                );
            }
        }
    }

    #[test]
    fn realistic_casio_basic_program_roundtrip() {
        let program = "\
ClrText
\"GUESS 1-10\"
RanInt#(1,10)->N
0->C
Lbl 1
\"GUESS=\"?->G
C+1->C
If G=N
Then Locate 1,4,\"YOU WIN!\"
Locate 1,5,C◢
Stop
Else If G<N
Then \"TOO LOW\"
Else \"TOO HIGH\"
IfEnd
IfEnd
Goto 1";

        let bytes = tokenize(program).unwrap();
        // Verify key authentic fx-9860GII byte sequences
        assert!(bytes.starts_with(&[0xF7, 0x18, 0x0D])); // ClrText\n
        assert!(bytes.windows(2).any(|w| w == [0x7F, 0x87])); // RanInt#(
        assert!(bytes.contains(&0x0E)); // ->
        assert!(bytes.contains(&0x89)); // +
        assert!(bytes.contains(&0x0C)); // ◢
        assert!(bytes.windows(2).any(|w| w == [0xF7, 0x00])); // If
        assert!(bytes.windows(2).any(|w| w == [0xF7, 0x10])); // Locate

        let detok = detokenize(&bytes);
        assert_eq!(detok, program);
        assert_eq!(tokenize(&detok).unwrap(), bytes);
    }

    #[test]
    fn supports_loops_getkey_lists_matrices_aliases_and_escapes() {
        let input = "\
For 1->I To 10 Step 2
If I>=5 And I<>7
Then I->List 1[I]
Mat A[1,1]*2+(-)3/4->X
End_Alias_Check:
Getkey=31=>Break
Next
Disp
\"PATH C:\\\\CASIO + 1\"
\\xF7\\xFE\\x01";

        let bytes = tokenize(input).unwrap();
        let detok = detokenize(&bytes);
        let bytes2 = tokenize(&detok).unwrap();
        assert_eq!(bytes, bytes2);

        // Verify aliases tokenized to authentic bytes
        let alias_bytes = tokenize("1<=2 Or 3!=4 And Pi*sqrt(theta) Disp").unwrap();
        let canonical = detokenize(&alias_bytes);
        assert_eq!(canonical, "1<=2 Or 3<>4 And π*√(θ) ◢");
        assert_eq!(tokenize(&canonical).unwrap(), alias_bytes);
    }

    #[test]
    fn g1m_build_program_parses_cleanly_with_fls0() {
        let src = "ClrText\nLocate 1,1,\"HELLO WORLD\"◢\n";
        let g1m = g1m_build_program("hello", src).unwrap();

        assert_eq!(
            fls0::validate_install_file("HELLO.g1m", &g1m).unwrap(),
            fls0::CasioFileKind::MainMem
        );
        let items = fls0::parse_g1m_items(&g1m);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].object_type, "PROGRAM");
        assert_eq!(items[0].directory, "system");
        assert_eq!(items[0].name, "HELLO");
        assert_eq!(items[0].size % 4, 0);

        let listed = g1m_list_programs(&g1m).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "HELLO");
        assert!(!listed[0].password_protected);
        assert_eq!(listed[0].source, src);
        assert_eq!(g1m_extract_program(&g1m, "hello").unwrap(), src);

        // Invalid names rejected
        assert!(g1m_build_program("", "1").is_err());
        assert!(g1m_build_program("TOOLONGNAME", "1").is_err());
    }

    #[test]
    fn g1m_replace_program_preserves_siblings_in_multi_object_container() {
        // Build a synthetic 2-program + 1-SETUP .g1m container
        let prog_a = build_program_payload([0; 10], &tokenize("\"A\"◢").unwrap());
        let prog_b = build_program_payload([0; 10], &tokenize("\"B\"◢").unwrap());
        let setup_payload = vec![0xAAu8; 24];

        let mut body = Vec::new();
        // Object 0: SETUP (non-program sibling before)
        {
            let mut oh = [0u8; 20];
            oh[0..5].copy_from_slice(b"SETUP");
            oh[19] = 1;
            body.extend_from_slice(&oh);
            let mut sh = [0u8; 24];
            sh[0..7].copy_from_slice(b"$GLOBAL");
            sh[8..13].copy_from_slice(b"SETUP");
            sh[16] = 0x30;
            sh[17..21].copy_from_slice(&(setup_payload.len() as u32).to_be_bytes());
            body.extend_from_slice(&sh);
            body.extend_from_slice(&setup_payload);
        }
        // Object 1: PROGRAM ALPHA
        {
            let mut oh = [0u8; 20];
            oh[0..7].copy_from_slice(b"PROGRAM");
            oh[19] = 1;
            body.extend_from_slice(&oh);
            let mut sh = [0u8; 24];
            sh[0..6].copy_from_slice(b"system");
            sh[8..13].copy_from_slice(b"ALPHA");
            sh[16] = 0x01;
            sh[17..21].copy_from_slice(&(prog_a.len() as u32).to_be_bytes());
            body.extend_from_slice(&sh);
            body.extend_from_slice(&prog_a);
        }
        // Object 2: PROGRAM BETA
        {
            let mut oh = [0u8; 20];
            oh[0..7].copy_from_slice(b"PROGRAM");
            oh[19] = 1;
            body.extend_from_slice(&oh);
            let mut sh = [0u8; 24];
            sh[0..6].copy_from_slice(b"system");
            sh[8..12].copy_from_slice(b"BETA");
            sh[16] = 0x01;
            sh[17..21].copy_from_slice(&(prog_b.len() as u32).to_be_bytes());
            body.extend_from_slice(&sh);
            body.extend_from_slice(&prog_b);
        }

        let total = G1M_HEADER_LEN + body.len();
        let mut hdr = [0xFFu8; G1M_HEADER_LEN];
        hdr[0..8].copy_from_slice(b"USBPower");
        hdr[8..14].copy_from_slice(&[0x62, 0x00, 0x10, 0x00, 0x10, 0x00]);
        let mut g1m = Vec::with_capacity(total);
        g1m.extend_from_slice(&encode_g1m_header(hdr, total, 3));
        g1m.extend_from_slice(&body);

        let new_alpha = "For 1->I To 5\nLocate 1,I,I*I\nNext\n";
        let updated = g1m_replace_program(&g1m, "ALPHA", new_alpha).unwrap();

        let items = fls0::parse_g1m_items(&updated);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].object_type, "SETUP");
        assert_eq!(items[0].size, 24);
        assert_eq!(items[1].name, "ALPHA");
        assert_eq!(items[2].name, "BETA");

        assert_eq!(g1m_extract_program(&updated, "ALPHA").unwrap(), new_alpha);
        assert_eq!(g1m_extract_program(&updated, "BETA").unwrap(), "\"B\"◢");

        // Header file size & control checksums match new length
        let dec_hdr = decode_g1m_header(&updated).unwrap();
        assert_eq!(read_be32(&dec_hdr[0x10..0x14]) as usize, updated.len());
        assert_eq!(
            dec_hdr[0x0E],
            (updated.len() as u32).wrapping_add(0x41) as u8
        );
        assert_eq!(
            dec_hdr[0x14],
            (updated.len() as u32).wrapping_add(0xB8) as u8
        );
    }

    #[test]
    fn backup_g2m_real_programs_roundtrip_if_present() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms/backup/BACKUP.g2m");
        if !path.exists() {
            return;
        }
        let data = std::fs::read(&path).unwrap();
        let (_, items) = parse_g1m_sub_items(&data).unwrap();
        let programs = g1m_list_programs(&data).unwrap();
        assert!(programs.len() >= 10, "expected real programs in BACKUP.g2m");

        // Every single real program in BACKUP.g2m must round-trip bit-for-bit!
        for item in items.iter().filter(|it| it.object_type == "PROGRAM") {
            let payload = &data[item.payload_offset..item.payload_offset + item.payload_size];
            let (_, _, orig_bytecode) = split_program_payload(payload);
            let detok = detokenize(orig_bytecode);
            let retok = tokenize(&detok)
                .unwrap_or_else(|e| panic!("failed to re-tokenize {}: {e}", item.decoded_name));
            assert_eq!(
                retok, orig_bytecode,
                "lossless round-trip mismatch on real program {}",
                item.decoded_name
            );
        }

        // Replacing one program in BACKUP.g2m preserves every other object cleanly
        let edited = g1m_replace_program(&data, "COLLATZ", "ClrText\n\"EDITED\"◢\n").unwrap();
        assert_eq!(
            g1m_extract_program(&edited, "COLLATZ").unwrap(),
            "ClrText\n\"EDITED\"◢\n"
        );
        // Sibling program after COLLATZ still intact
        assert_eq!(
            g1m_extract_program(&edited, "QUADFORM").unwrap(),
            g1m_extract_program(&data, "QUADFORM").unwrap()
        );
        // All 101 sub-items still parse cleanly
        let (_, edited_items) = parse_g1m_sub_items(&edited).unwrap();
        assert_eq!(edited_items.len(), items.len());
    }
}
