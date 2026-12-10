//! Steam-style launch options, as pasted from ProtonDB:
//! `PROTON_USE_WINED3D=1 gamemoderun %command% -dx11`.
//!
//! Before `%command%`: leading `VAR=value` words are environment variables, the rest
//! is a wrapper command. After it: extra game arguments. Without `%command%`, Steam
//! appends everything as arguments; kettle additionally treats leading `VAR=value`
//! words as environment, since that is almost always what was meant.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub env: Vec<(String, String)>,
    pub wrapper: Vec<String>,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("launch options: {0}")]
pub struct OptionsError(pub String);

fn is_env_assignment(word: &str) -> Option<(String, String)> {
    let (k, v) = word.split_once('=')?;
    let mut chars = k.chars();
    let first = chars.next()?;
    ((first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then(|| (k.to_string(), v.to_string()))
}

impl LaunchOptions {
    pub fn parse(input: &str) -> Result<Self, OptionsError> {
        let words = split_words(input)?;
        let mut out = LaunchOptions::default();
        let cmd = words.iter().position(|w| w == "%command%");
        let (before, after) = match cmd {
            Some(i) => (&words[..i], &words[i + 1..]),
            None => {
                let n = words.iter().take_while(|w| is_env_assignment(w).is_some()).count();
                (&words[..n], &words[n..])
            }
        };
        let mut in_env = true;
        for w in before {
            match is_env_assignment(w).filter(|_| in_env) {
                Some(kv) => out.env.push(kv),
                None => {
                    in_env = false;
                    out.wrapper.push(w.clone());
                }
            }
        }
        if after.iter().any(|w| w == "%command%") {
            return Err(OptionsError("%command% appears more than once".into()));
        }
        out.args = after.to_vec();
        Ok(out)
    }
}

/// Split like a POSIX shell: whitespace separates words; single quotes are literal;
/// double quotes allow `\"` and `\\`; a backslash outside quotes escapes one character.
pub fn split_words(input: &str) -> Result<Vec<String>, OptionsError> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err(OptionsError("unclosed single quote".into())),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\' | '$' | '`')) => cur.push(c),
                            Some(c) => {
                                cur.push('\\');
                                cur.push(c);
                            }
                            None => return Err(OptionsError("unclosed double quote".into())),
                        },
                        Some(c) => cur.push(c),
                        None => return Err(OptionsError("unclosed double quote".into())),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(c) = chars.next() {
                    cur.push(c);
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn protondb_style() {
        let o = LaunchOptions::parse("PROTON_USE_WINED3D=1 DXVK_ASYNC=1 %command% -dx11 -skipintro").unwrap();
        assert_eq!(o.env, env(&[("PROTON_USE_WINED3D", "1"), ("DXVK_ASYNC", "1")]));
        assert!(o.wrapper.is_empty());
        assert_eq!(o.args, ["-dx11", "-skipintro"]);
    }

    #[test]
    fn wrappers() {
        let o = LaunchOptions::parse("MANGOHUD=1 gamemoderun mangohud %command%").unwrap();
        assert_eq!(o.env, env(&[("MANGOHUD", "1")]));
        assert_eq!(o.wrapper, ["gamemoderun", "mangohud"]);
        // An assignment after a wrapper belongs to the wrapper (e.g. `env FOO=1`).
        let o = LaunchOptions::parse("env FOO=1 %command%").unwrap();
        assert!(o.env.is_empty());
        assert_eq!(o.wrapper, ["env", "FOO=1"]);
    }

    #[test]
    fn without_command_placeholder() {
        let o = LaunchOptions::parse("-novid -windowed").unwrap();
        assert_eq!(o.args, ["-novid", "-windowed"]);
        let o = LaunchOptions::parse("PROTON_NO_ESYNC=1 -novid").unwrap();
        assert_eq!(o.env, env(&[("PROTON_NO_ESYNC", "1")]));
        assert_eq!(o.args, ["-novid"]);
        assert_eq!(LaunchOptions::parse("   ").unwrap(), LaunchOptions::default());
    }

    #[test]
    fn quoting() {
        let o = LaunchOptions::parse(r#"WINEDLLOVERRIDES="dinput8=n,b" %command% -name 'Player One' a\ b"#).unwrap();
        assert_eq!(o.env, env(&[("WINEDLLOVERRIDES", "dinput8=n,b")]));
        assert_eq!(o.args, ["-name", "Player One", "a b"]);
        assert!(LaunchOptions::parse("'oops").is_err());
        assert!(LaunchOptions::parse("%command% %command%").is_err());
        assert_eq!(split_words(r#""a \"q\" \n""#).unwrap(), [r#"a "q" \n"#]);
    }
}
