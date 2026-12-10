//! Finding Proton builds installed by Steam or umu.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProtonInstall {
    pub name: String,
    pub path: PathBuf,
}

/// Proton builds in Steam libraries (`steamapps/common/Proton*`) and in
/// `compatibilitytools.d` (GE-Proton downloaded by umu or by hand).
pub fn installed(steam_root: Option<&Path>, libraries: &[PathBuf]) -> Vec<ProtonInstall> {
    let mut dirs: Vec<PathBuf> = libraries.iter().map(|l| l.join("steamapps/common")).collect();
    if let Some(root) = steam_root {
        dirs.push(root.join("compatibilitytools.d"));
    }
    let mut out: Vec<ProtonInstall> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if !path.join("proton").is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if !out.iter().any(|p| p.path == path) {
                out.push(ProtonInstall { name, path });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Steam's internal tool name for a Proton folder (`proton_experimental`,
/// `proton_9`…); custom tools in `compatibilitytools.d` use their folder name.
pub fn internal_name(p: &ProtonInstall) -> String {
    let n = p.name.as_str();
    match n {
        "Proton - Experimental" => "proton_experimental".into(),
        "Proton Hotfix" => "proton_hotfix".into(),
        _ => match stable_major(n) {
            Some(major) => format!("proton_{major}"),
            None => n.to_string(),
        },
    }
}

/// `Proton 9.0` / `Proton 9.0 (Beta)` → 9.
fn stable_major(name: &str) -> Option<u32> {
    name.strip_prefix("Proton ")?.split(['.', ' ']).next()?.parse().ok()
}

/// The global "Run other titles with" choice from Steam's `config/config.vdf`.
pub fn parse_global_compat_tool(config_vdf: &str) -> Option<String> {
    use keyvalues_serde::parser::{Obj, Vdf};
    fn get<'a>(o: &'a Obj<'_>, key: &str) -> Option<&'a keyvalues_serde::parser::Value<'a>> {
        o.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).and_then(|(_, v)| v.first())
    }
    let vdf = keyvalues_serde::parser::parse(config_vdf).map(Vdf::from).ok()?;
    let mut obj = vdf.value.get_obj()?;
    for key in ["Software", "Valve", "Steam", "CompatToolMapping", "0"] {
        obj = get(obj, key)?.get_obj()?;
    }
    let name = get(obj, "name")?.get_str()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// The Proton Steam uses for games without a per-game choice: the global setting if
/// there is one, otherwise the newest stable official Proton (then betas, then
/// Experimental).
pub fn steam_default(steam_root: &Path, protons: &[ProtonInstall]) -> Option<ProtonInstall> {
    let global = std::fs::read_to_string(steam_root.join("config/config.vdf"))
        .ok()
        .and_then(|t| parse_global_compat_tool(&t));
    if let Some(name) = global
        && let Some(p) = protons.iter().find(|p| internal_name(p) == name)
    {
        return Some(p.clone());
    }
    newest_official(protons)
}

fn newest_official(protons: &[ProtonInstall]) -> Option<ProtonInstall> {
    let ranked = |p: &&ProtonInstall| -> Option<(u8, u32)> {
        let major = stable_major(&p.name)?;
        Some((u8::from(!p.name.contains("Beta")), major))
    };
    protons
        .iter()
        .filter_map(|p| ranked(&p).map(|r| (r, p)))
        .max_by_key(|(r, _)| *r)
        .map(|(_, p)| p.clone())
        .or_else(|| protons.iter().find(|p| p.name == "Proton - Experimental").cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> ProtonInstall {
        ProtonInstall { name: name.into(), path: PathBuf::from("/x").join(name) }
    }

    #[test]
    fn steam_default_choice() {
        let all = [p("Proton 8.0"), p("Proton 9.0 (Beta)"), p("Proton - Experimental"), p("Proton Hotfix")];
        assert_eq!(newest_official(&all).unwrap().name, "Proton 8.0", "stable beats beta");
        assert_eq!(newest_official(&all[1..]).unwrap().name, "Proton 9.0 (Beta)");
        assert_eq!(newest_official(&all[2..]).unwrap().name, "Proton - Experimental");
        assert_eq!(internal_name(&p("Proton 9.0 (Beta)")), "proton_9");
        assert_eq!(internal_name(&p("GE-Proton11-17")), "GE-Proton11-17");

        let cfg = r#""InstallConfigStore"
{
	"Software"
	{
		"valve"
		{
			"Steam"
			{
				"CompatToolMapping"
				{
					"0"
					{
						"name"		"proton_experimental"
						"config"		""
						"priority"		"75"
					}
				}
			}
		}
	}
}"#;
        assert_eq!(parse_global_compat_tool(cfg).as_deref(), Some("proton_experimental"));
        assert_eq!(parse_global_compat_tool(&cfg.replace("proton_experimental", "")), None);
    }

    #[test]
    fn finds_proton_dirs() {
        let root = std::env::temp_dir().join(format!("kettle-proton-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["steamapps/common/Proton - Experimental", "compatibilitytools.d/GE-Proton10-1"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("proton"), b"").unwrap();
        }
        std::fs::create_dir_all(root.join("steamapps/common/Some Game")).unwrap();
        let found = installed(Some(&root), std::slice::from_ref(&root));
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["GE-Proton10-1", "Proton - Experimental"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
