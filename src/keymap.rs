//! Finds which physical keys type the letters used in shortcuts, so Ctrl+C
//! works on any layout without loading libxkbcommon.

/// Evdev key codes for the letters a, c, n, v and x.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Letters {
    pub a: u32,
    pub c: u32,
    pub n: u32,
    pub v: u32,
    pub x: u32,
}

/// Positions on a QWERTY keyboard; also right for layouts without Latin letters.
pub const QWERTY: Letters = Letters { a: 30, c: 46, n: 49, v: 47, x: 45 };

pub fn find_letters(keymap: &str) -> Letters {
    let find = |letter: &str| {
        let symbols = &keymap[keymap.find("xkb_symbols")?..];
        let name = symbols.split("key ").skip(1).find_map(|key| {
            let (name, rest) = key.split_once('{')?;
            let body = rest.split('}').next()?;
            // Skip the brackets of `symbols[1]= [ c, C ]`.
            let levels = body.split('[').skip(1).filter_map(|part| part.split(']').next());
            let first = levels.map(str::trim).find(|l| !l.is_empty() && !l.starts_with("Group") && l.parse::<u32>().is_err())?;
            (first.split(',').next()?.trim() == letter).then(|| name.trim())
        })?;
        let code = keymap.split(name).nth(1)?.trim_start().strip_prefix('=')?;
        // XKB key codes are evdev codes plus 8.
        code.split(';').next()?.trim().parse::<u32>().ok()?.checked_sub(8)
    };
    Letters {
        a: find("a").unwrap_or(QWERTY.a),
        c: find("c").unwrap_or(QWERTY.c),
        n: find("n").unwrap_or(QWERTY.n),
        v: find("v").unwrap_or(QWERTY.v),
        x: find("x").unwrap_or(QWERTY.x),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_layout() {
        let keymap = r#"xkb_keymap {
            xkb_keycodes "x" { <AC01> = 38; <AD01> = 24; <AB03> = 54; };
            xkb_symbols "x" {
                key <AD01> { [ a, A ] };
                key <AB03> { type= "ALPHABETIC", symbols[1]= [ c, C ] };
                key <AC01> { [ q, Q ] };
            }; };"#;
        let letters = find_letters(keymap);
        assert_eq!((letters.a, letters.c), (16, 46));
        assert_eq!(letters.v, QWERTY.v);
        assert_eq!(find_letters("nonsense"), QWERTY);
    }
}
