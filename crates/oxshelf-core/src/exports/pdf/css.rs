use std::ops::Range;

use cssparser::{Delimiter, Parser, Token};

pub(super) enum Edit {
    Asset(String),
    Import { reference: String, media: String },
    Remove,
}

pub(super) fn edits(css: &str, restricted: bool) -> Vec<(Range<usize>, Edit)> {
    let mut parser = Parser::new(css);
    let mut edits = Vec::new();
    walk(&mut parser, &mut edits, 0, restricted);
    edits
}

fn walk(parser: &mut Parser<'_>, edits: &mut Vec<(Range<usize>, Edit)>, depth: u8, restricted: bool) {
    loop {
        let start = parser.position().byte_index();
        let Ok(token) = parser.next_including_whitespace_and_comments().cloned() else {
            break;
        };
        let edit = match token {
            Token::AtKeyword(name) if name.eq_ignore_ascii_case("import") => {
                let import = parser
                    .parse_until_after(Delimiter::Semicolon, |p| {
                        let reference = p.expect_url_or_string()?.to_string();
                        let media_start = p.position();
                        while p.next().is_ok() {}
                        Ok::<_, cssparser::ParseError<()>>((
                            reference,
                            p.slice_from(media_start).trim().to_owned(),
                        ))
                    })
                    .ok();
                Some(import.map_or(Edit::Remove, |(reference, media)| Edit::Import {
                    reference,
                    media,
                }))
            }
            Token::UnquotedUrl(url) => Some(Edit::Asset(url.to_string())),
            Token::Function(name) if name.eq_ignore_ascii_case("url") => {
                let reference = parser
                    .parse_nested_block(|p| {
                        Ok::<_, cssparser::ParseError<()>>(p.expect_string()?.to_string())
                    })
                    .ok();
                Some(reference.map_or(Edit::Remove, Edit::Asset))
            }
            Token::Function(name) if restricted && !safe_function(&name) => {
                let _ = parser.parse_nested_block(|p| {
                    while p.next().is_ok() {}
                    Ok::<_, cssparser::ParseError<()>>(())
                });
                Some(Edit::Remove)
            }
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => {
                let _ = parser.parse_nested_block(|p| {
                    if depth < 24 {
                        walk(p, edits, depth + 1, restricted);
                    } else {
                        let start = p.position().byte_index();
                        while p.next().is_ok() {}
                        edits.push((start..p.position().byte_index(), Edit::Remove));
                    }
                    Ok::<_, cssparser::ParseError<()>>(())
                });
                None
            }
            // Old rendering engines can interpret these as executable CSS.
            Token::Ident(name)
                if restricted
                    && ["behavior", "-ms-behavior", "-moz-binding"]
                        .iter()
                        .any(|property| name.eq_ignore_ascii_case(property)) =>
            {
                Some(Edit::Remove)
            }
            Token::BadUrl(_) => Some(Edit::Remove),
            _ => None,
        };
        if let Some(edit) = edit {
            edits.push((start..parser.position().byte_index(), edit));
        }
    }
}

fn safe_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "attr"
            | "calc"
            | "clamp"
            | "counter"
            | "counters"
            | "cubic-bezier"
            | "format"
            | "hsl"
            | "hsla"
            | "linear-gradient"
            | "local"
            | "matrix"
            | "max"
            | "min"
            | "radial-gradient"
            | "repeat"
            | "repeating-linear-gradient"
            | "repeating-radial-gradient"
            | "rgb"
            | "rgba"
            | "rotate"
            | "scale"
            | "translate"
            | "translatex"
            | "translatey"
            | "var"
    )
}
