use std::path::Path;

use serde_json::{Map, Value};

use crate::console::{Commands, Console, clap};
use crate::foundation::Application;

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<LangPublish>();
}

/// Write Laravel's own text to a language file.
#[derive(clap::Parser)]
#[command(name = "lang:publish")]
struct LangPublish {
    /// The language to write, such as `es`; `APP_LOCALE` when omitted.
    locale: Option<String>,
    /// Write the English text again over translations already in the file.
    #[arg(long)]
    force: bool,
}

#[crate::console::command]
impl LangPublish {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<u8> {
        let locale = self.locale.unwrap_or_else(|| app.config().app.locale.clone());
        if locale.is_empty() || locale.contains(['/', '\\', '.', '\0']) {
            console.error(format!("`{locale}` isn't a language name"));
            return Ok(1);
        }
        let directory = app.config().app.base_path.join("lang");
        let path = directory.join(format!("{locale}.json"));

        let mut lines = match read(&path) {
            Ok(lines) => lines,
            Err(error) => {
                console.error(error);
                return Ok(1);
            }
        };
        let mut added = 0;
        for (text, english) in framework()? {
            match lines.get(&text) {
                Some(_) if !self.force => {}
                existing => {
                    added += usize::from(existing.is_none());
                    lines.insert(text, english);
                }
            }
        }

        std::fs::create_dir_all(&directory).map_err(|error| {
            anyhow::Error::new(error).context(format!("failed to create `{}`", directory.display()))
        })?;
        let mut contents = serde_json::to_string_pretty(&Value::Object(lines)).map_err(anyhow::Error::new)?;
        contents.push('\n');
        std::fs::write(&path, contents)
            .map_err(|error| anyhow::Error::new(error).context(format!("failed to write `{}`", path.display())))?;

        console.success(format!(
            "Language file [lang/{locale}.json] published with {added} new lines."
        ));

        Ok(0)
    }
}

/// The translations already in the file, in their order, or none when there's no file.
fn read(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(lines)) if lines.values().all(Value::is_string) => Ok(lines),
            _ => Err(format!("`{}` isn't a JSON object of strings", path.display())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(format!("`{}` can't be read: {error}", path.display())),
    }
}

/// Every text Laravel itself translates, with its English wording, from `resources/lang/en.json`.
fn framework() -> crate::Result<Map<String, Value>> {
    match serde_json::from_str(include_str!("../../resources/lang/en.json")) {
        Ok(Value::Object(lines)) => Ok(lines),
        _ => Err(anyhow::anyhow!("the framework's `resources/lang/en.json` isn't a JSON object").into()),
    }
}
