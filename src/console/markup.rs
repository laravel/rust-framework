use std::fmt::Write;

mod palette;

/// Escape literal text for interpolation into [`Console::markup`](super::Console::markup).
///
/// Escapes backslashes and opening angle brackets. It removes terminal escape sequences and
/// control characters other than newlines and tabs, so untrusted text cannot add styling.
///
/// ```no_run
/// # fn example(console: &mut laravel::console::Console, name: &str) {
/// use laravel::console::escape_markup;
/// console.markup(format!("<fg=sky-400>Hello, {}.</>", escape_markup(name)));
/// # }
/// ```
#[must_use]
pub fn escape_markup(text: impl AsRef<str>) -> String {
    let mut escaped = String::new();
    for character in clean(text.as_ref()).chars() {
        if matches!(character, '\\' | '<') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[derive(Clone, Copy)]
pub(crate) enum Colors {
    Plain,
    Ansi,
    Indexed,
    Rgb,
}

#[derive(Clone, Copy)]
enum Color {
    Ansi(u8),
    Rgb([u8; 3]),
}

#[derive(Clone, Copy, Default)]
struct Style {
    foreground: Option<Color>,
    background: Option<Color>,
    options: u8,
}

pub(crate) fn render(text: &str, colors: Colors) -> String {
    let text = clean(text);
    let mut remaining = text.as_str();
    let mut output = String::new();
    let mut literal = String::new();
    let mut style = Style::default();
    let mut stack: Vec<(Style, bool)> = Vec::new();

    while !remaining.is_empty() {
        if let Some(escaped) = remaining.strip_prefix('\\')
            && let Some(character @ ('\\' | '<')) = escaped.chars().next()
        {
            literal.push(character);
            remaining = &escaped[character.len_utf8()..];
            continue;
        }

        if remaining.starts_with('<') {
            let Some(end) = remaining.find('>') else {
                literal.push_str(remaining);
                break;
            };
            let tag = &remaining[1..end];
            style.write(&mut output, &literal, colors);
            literal.clear();

            if tag == "/" {
                if let Some((outer, recognized)) = stack.pop() {
                    if !recognized {
                        literal.push_str("</>");
                    }
                    style = outer;
                } else {
                    literal.push_str("</>");
                }
            } else {
                let parsed = style.with_tag(tag);
                stack.push((style, parsed.is_some()));
                if let Some(inner) = parsed {
                    style = inner;
                } else {
                    literal.push_str(&remaining[..=end]);
                }
            }
            remaining = &remaining[end + 1..];
        } else {
            let Some(character) = remaining.chars().next() else {
                break;
            };
            literal.push(character);
            remaining = &remaining[character.len_utf8()..];
        }
    }
    style.write(&mut output, &literal, colors);
    output
}

fn clean(text: &str) -> String {
    console::strip_ansi_codes(text)
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect()
}

impl Style {
    fn with_tag(mut self, tag: &str) -> Option<Self> {
        let mut seen = 0;
        for attribute in tag.split(';') {
            let (key, value) = attribute.split_once('=')?;
            let field = match key {
                "fg" => {
                    self.foreground = Some(Color::parse(value)?);
                    1
                }
                "bg" => {
                    self.background = Some(Color::parse(value)?);
                    2
                }
                "options" => {
                    for option in value.split(',') {
                        self.options |= match option {
                            "bold" => 1,
                            "underscore" => 2,
                            "blink" => 4,
                            "reverse" => 8,
                            "conceal" => 16,
                            _ => return None,
                        };
                    }
                    4
                }
                _ => return None,
            };
            if seen & field != 0 {
                return None;
            }
            seen |= field;
        }
        Some(self)
    }

    fn write(self, output: &mut String, text: &str, colors: Colors) {
        if text.is_empty() {
            return;
        }
        if matches!(colors, Colors::Plain)
            || (self.foreground.is_none() && self.background.is_none() && self.options == 0)
        {
            output.push_str(text);
            return;
        }

        for (color, background) in [(self.foreground, false), (self.background, true)] {
            if let Some(color) = color {
                color.write(output, background, colors);
            }
        }
        for (bit, code) in [(1, 1), (2, 4), (4, 5), (8, 7), (16, 8)] {
            if self.options & bit != 0 {
                let _ = write!(output, "\x1b[{code}m");
            }
        }
        output.push_str(text);
        output.push_str("\x1b[0m");
    }
}

impl Color {
    fn parse(value: &str) -> Option<Self> {
        let named = match value {
            "black" => Some(0),
            "red" => Some(1),
            "green" => Some(2),
            "yellow" => Some(3),
            "blue" => Some(4),
            "magenta" => Some(5),
            "cyan" => Some(6),
            "white" => Some(7),
            "gray" => Some(8),
            "bright-red" => Some(9),
            "bright-green" => Some(10),
            "bright-yellow" => Some(11),
            "bright-blue" => Some(12),
            "bright-magenta" => Some(13),
            "bright-cyan" => Some(14),
            "bright-white" => Some(15),
            _ => None,
        };
        if let Some(index) = named {
            return Some(Self::Ansi(index));
        }
        if let Some(hex) = value.strip_prefix('#') {
            let rgb = match hex.len() {
                3 if hex.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
                    let mut rgb = [0; 3];
                    for (channel, byte) in rgb.iter_mut().zip(hex.bytes()) {
                        *channel = (byte as char).to_digit(16)? as u8 * 17;
                    }
                    rgb
                }
                6 => hex::decode(hex).ok()?.try_into().ok()?,
                _ => return None,
            };
            return Some(Self::Rgb(rgb));
        }
        palette::rgb(value).map(Self::Rgb)
    }

    fn write(self, output: &mut String, background: bool, colors: Colors) {
        let prefix = if background { 48 } else { 38 };
        let index = match self {
            Self::Ansi(index) => index,
            Self::Rgb([red, green, blue]) if matches!(colors, Colors::Rgb) => {
                let _ = write!(output, "\x1b[{prefix};2;{red};{green};{blue}m");
                return;
            }
            Self::Rgb(rgb) => {
                let range = if matches!(colors, Colors::Indexed) {
                    16..=255
                } else {
                    0..=15
                };
                let index = range
                    .min_by_key(|index| {
                        xterm_rgb(*index)
                            .into_iter()
                            .zip(rgb)
                            .map(|(left, right)| (i32::from(left) - i32::from(right)).pow(2))
                            .sum::<i32>()
                    })
                    .expect("the palette range isn't empty");
                if matches!(colors, Colors::Indexed) {
                    let _ = write!(output, "\x1b[{prefix};5;{index}m");
                    return;
                }
                index
            }
        };
        let code = if index < 8 { 30 + index } else { 90 + index - 8 } + if background { 10 } else { 0 };
        let _ = write!(output, "\x1b[{code}m");
    }
}

fn xterm_rgb(index: u8) -> [u8; 3] {
    const ANSI: [[u8; 3]; 16] = [
        [0, 0, 0],
        [128, 0, 0],
        [0, 128, 0],
        [128, 128, 0],
        [0, 0, 128],
        [128, 0, 128],
        [0, 128, 128],
        [192, 192, 192],
        [128, 128, 128],
        [255, 0, 0],
        [0, 255, 0],
        [255, 255, 0],
        [0, 0, 255],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 255],
    ];
    match index {
        0..=15 => ANSI[index as usize],
        16..=231 => {
            let index = index - 16;
            let levels = [0, 95, 135, 175, 215, 255];
            [
                levels[(index / 36) as usize],
                levels[(index / 6 % 6) as usize],
                levels[(index % 6) as usize],
            ]
        }
        _ => [8 + (index - 232) * 10; 3],
    }
}
