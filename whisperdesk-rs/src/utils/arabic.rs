//! Moldagem mínima de árabe para exibição.
//!
//! O sistema de texto do gpui no Windows reordena os trechos RTL antes de moldá-los, o que
//! quebra as ligações entre as letras árabes (sai "ة ي ب ر ع ل ا" com ligatura لا indevida).
//! Convertendo as letras para as formas de apresentação (FE70–FEFF) já ligadas, o texto
//! aparece corretamente: essas formas não sofrem nova moldagem.

/// (isolada, final, inicial, medial); 0 = forma inexistente (letra que só liga à direita).
fn forms(c: char) -> Option<[u32; 4]> {
    let f = |i: u32, n: u32| -> [u32; 4] {
        if n == 2 {
            [i, i + 1, 0, 0]
        } else if n == 1 {
            [i, 0, 0, 0]
        } else {
            [i, i + 1, i + 2, i + 3]
        }
    };
    Some(match c as u32 {
        0x0621 => f(0xFE80, 1),
        0x0622 => f(0xFE81, 2),
        0x0623 => f(0xFE83, 2),
        0x0624 => f(0xFE85, 2),
        0x0625 => f(0xFE87, 2),
        0x0626 => f(0xFE89, 4),
        0x0627 => f(0xFE8D, 2),
        0x0628 => f(0xFE8F, 4),
        0x0629 => f(0xFE93, 2),
        0x062A => f(0xFE95, 4),
        0x062B => f(0xFE99, 4),
        0x062C => f(0xFE9D, 4),
        0x062D => f(0xFEA1, 4),
        0x062E => f(0xFEA5, 4),
        0x062F => f(0xFEA9, 2),
        0x0630 => f(0xFEAB, 2),
        0x0631 => f(0xFEAD, 2),
        0x0632 => f(0xFEAF, 2),
        0x0633 => f(0xFEB1, 4),
        0x0634 => f(0xFEB5, 4),
        0x0635 => f(0xFEB9, 4),
        0x0636 => f(0xFEBD, 4),
        0x0637 => f(0xFEC1, 4),
        0x0638 => f(0xFEC5, 4),
        0x0639 => f(0xFEC9, 4),
        0x063A => f(0xFECD, 4),
        0x0641 => f(0xFED1, 4),
        0x0642 => f(0xFED5, 4),
        0x0643 => f(0xFED9, 4),
        0x0644 => f(0xFEDD, 4),
        0x0645 => f(0xFEE1, 4),
        0x0646 => f(0xFEE5, 4),
        0x0647 => f(0xFEE9, 4),
        0x0648 => f(0xFEED, 2),
        0x0649 => f(0xFEEF, 2),
        0x064A => f(0xFEF1, 4),
        // persa / urdu
        0x0679 => f(0xFB66, 4),
        0x067E => f(0xFB56, 4),
        0x0686 => f(0xFB7A, 4),
        0x0688 => f(0xFB88, 2),
        0x0691 => f(0xFB8C, 2),
        0x0698 => f(0xFB8A, 2),
        0x06A9 => f(0xFB8E, 4),
        0x06AF => f(0xFB92, 4),
        0x06BA => f(0xFB9E, 2),
        0x06BE => f(0xFBAA, 4),
        0x06C1 => f(0xFBA6, 4),
        0x06CC => f(0xFBFC, 4),
        0x06D2 => f(0xFBAE, 2),
        _ => return None,
    })
}

fn transparent(c: char) -> bool {
    matches!(c as u32, 0x064B..=0x065F | 0x0670)
}

fn joins_next(c: char) -> bool {
    c == '\u{0640}' || forms(c).map(|f| f[2] != 0).unwrap_or(false)
}

fn joins_prev(c: char) -> bool {
    c == '\u{0640}' || forms(c).map(|f| f[1] != 0).unwrap_or(false)
}

fn lam_alef(alef: char) -> Option<u32> {
    match alef as u32 {
        0x0622 => Some(0xFEF5),
        0x0623 => Some(0xFEF7),
        0x0625 => Some(0xFEF9),
        0x0627 => Some(0xFEFB),
        _ => None,
    }
}

pub fn has_arabic(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x0600..=0x06FF))
}

/// Prepara um texto com árabe para exibição: formas ligadas e, no Windows, ordem visual.
pub fn shape(s: &str) -> String {
    if !has_arabic(s) {
        return s.to_string();
    }
    visual(&join_forms(s))
}

fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// O DirectWrite do gpui desenha tudo com nível bidi 0 (da esquerda para a direita); a ordem
/// visual é resolvida aqui, linha a linha, pelo algoritmo bidi do Unicode.
pub fn visual(s: &str) -> String {
    if !cfg!(windows) || !s.chars().any(is_rtl_char) {
        return s.to_string();
    }
    use unicode_bidi::BidiInfo;
    s.split('\n')
        .map(|line| {
            if line.is_empty() {
                return String::new();
            }
            let info = BidiInfo::new(line, None);
            match info.paragraphs.first() {
                Some(p) => info.reorder_line(p, p.range.clone()).into_owned(),
                None => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Converte as letras árabes para as formas de apresentação ligadas (ordem lógica mantida).
pub fn join_forms(s: &str) -> String {
    if !has_arabic(s) {
        return s.to_string();
    }
    let cs: Vec<char> = s.chars().collect();
    let prev_letter = |i: usize| -> Option<char> { cs[..i].iter().rev().find(|c| !transparent(**c)).copied() };
    let next_letter = |i: usize| -> Option<(usize, char)> {
        cs.iter().enumerate().skip(i + 1).find(|(_, c)| !transparent(**c)).map(|(j, c)| (j, *c))
    };
    let mut out = String::with_capacity(s.len() * 2);
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let Some(f) = forms(c) else {
            out.push(c);
            i += 1;
            continue;
        };
        let jp = prev_letter(i).map(|p| joins_next(p)).unwrap_or(false) && f[1] != 0;
        // ligatura lam + alef
        if c == '\u{0644}' {
            if let Some((j, a)) = next_letter(i) {
                if let Some(l) = lam_alef(a) {
                    out.push(char::from_u32(if jp { l + 1 } else { l }).unwrap_or(c));
                    for t in &cs[i + 1..j] {
                        out.push(*t);
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        let jn = f[2] != 0 && next_letter(i).map(|(_, n)| joins_prev(n)).unwrap_or(false);
        let code = match (jp, jn) {
            (true, true) => f[3],
            (true, false) => f[1],
            (false, true) => f[2],
            (false, false) => f[0],
        };
        out.push(char::from_u32(code).unwrap_or(c));
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arabic_name() {
        let s = join_forms("\u{0627}\u{0644}\u{0639}\u{0631}\u{0628}\u{064a}\u{0629}");
        let v: Vec<u32> = s.chars().map(|c| c as u32).collect();
        assert_eq!(v, vec![0xFE8D, 0xFEDF, 0xFECC, 0xFEAE, 0xFE91, 0xFEF4, 0xFE94]);
        assert_eq!(shape("abc"), "abc");
        // lam-alef
        assert_eq!(join_forms("\u{0644}\u{0627}").chars().map(|c| c as u32).collect::<Vec<_>>(), vec![0xFEFB]);
    }

    #[cfg(windows)]
    #[test]
    fn visual_order() {
        // RTL puro sai invertido; números e latim mantêm a ordem interna
        let v: Vec<u32> = shape("\u{0644}\u{0627}\u{0628}").chars().map(|c| c as u32).collect();
        assert_eq!(v, vec![0xFE8F, 0xFEFB]);
        assert_eq!(shape("\u{0628} 12"), "12 \u{FE8F}");
        assert_eq!(shape("a \u{0628}\u{0628} b"), "a \u{FE90}\u{FE91} b");
    }
}
