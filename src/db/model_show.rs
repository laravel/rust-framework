//! The `model:show` command.

use crate::console::ConsoleInternals as _;

use comfy_table::Cell;

use crate::Result;
use crate::console::theme::Tone;
use crate::console::{Console, clap};
use crate::container::Inject;
use crate::db::DatabaseManager;
use crate::db::schema::Column;
use crate::model::{__Description, __Registration};

/// Show a model's table, columns, and relations.
#[derive(clap::Parser)]
#[command(name = "model:show")]
pub(super) struct ModelShow {
    /// The model's name, such as `User`, or its path, such as `app::models::User`.
    model: String,
    /// Print the model as JSON.
    #[arg(long)]
    json: bool,
}

#[crate::console::command]
impl ModelShow {
    async fn handle(self, manager: Inject<DatabaseManager>, console: &mut Console) -> Result<u8> {
        let Some(model) = find(&self.model, console) else {
            return Ok(1);
        };
        let description = (model.describe)();
        let connection = match description.connection {
            Some(name) => manager.connection(name)?,
            None => manager.default_connection()?,
        };
        // The table may not exist yet, so the model is described without its database types.
        let table = connection.schema().columns(description.table).await.unwrap_or_default();
        let columns = columns(model, &description, &table);
        let relations: Vec<_> = model
            .relations
            .iter()
            .map(|(name, kind, related)| serde_json::json!({ "name": name, "type": kind, "related": related }))
            .collect();

        if self.json {
            let json = serde_json::json!({
                "model": model.path,
                "table": description.table,
                "connection": connection.name(),
                "key": description.key,
                "route_key": description.route_key,
                "morph": description.morph,
                "created_at": description.created_at,
                "updated_at": description.updated_at,
                "columns": columns.iter().map(Described::json).collect::<Vec<_>>(),
                "relations": relations,
            });
            console.line(serde_json::to_string(&json)?);
            return Ok(0);
        }

        let timestamps: Vec<_> = [description.created_at, description.updated_at]
            .into_iter()
            .flatten()
            .collect();
        console.listing(
            vec!["Model", model.path],
            [
                ("Table", description.table.to_owned()),
                (
                    "Connection",
                    format!("{} ({})", connection.name(), connection.driver_name()),
                ),
                ("Key", description.key.to_owned()),
                ("Route key", description.route_key.to_owned()),
                ("Morph name", description.morph.to_owned()),
                (
                    "Timestamps",
                    if timestamps.is_empty() {
                        "none".to_owned()
                    } else {
                        timestamps.join(", ")
                    },
                ),
            ]
            .into_iter()
            .map(|(label, value)| vec![Cell::new(label), Cell::new(value)]),
        );

        if table.is_empty() {
            console.warn(format!(
                "table `{}` doesn't exist on connection `{}`; run your migrations to see its database types",
                description.table,
                connection.name()
            ));
        }
        let renamed = columns
            .iter()
            .any(|column| column.field.is_some_and(|field| field != column.name));
        let mut headers = vec!["Column"];
        if renamed {
            headers.push("Field");
        }
        headers.push("Rust type");
        if !table.is_empty() {
            headers.push("Database type");
        }
        headers.push("Attributes");
        let warning = Tone::Warning.table(console.stdout_colors());
        let rows: Vec<_> = columns
            .iter()
            .map(|column| {
                let mut row = vec![Cell::new(column.name)];
                if renamed {
                    row.push(Cell::new(column.field.unwrap_or_default()));
                }
                row.push(Cell::new(column.rust_type.unwrap_or_default()));
                if !table.is_empty() {
                    row.push(Cell::new(column.database_type.unwrap_or("missing")));
                }
                let attributes = column.attributes().join(", ");
                let mut attributes = Cell::new(attributes);
                if column.field.is_none() || column.database_type.is_none() {
                    attributes = attributes.fg(warning);
                }
                row.push(attributes);
                row
            })
            .collect();
        console.listing(headers, rows);

        if !model.relations.is_empty() {
            console.listing(
                vec!["Relation", "Type", "Related"],
                model
                    .relations
                    .iter()
                    .map(|(name, kind, related)| vec![Cell::new(name), Cell::new(kind), Cell::new(related)]),
            );
        }

        Ok(0)
    }
}

/// The registered model that `name` names, or `None` after reporting why there isn't one.
fn find(name: &str, console: &mut Console) -> Option<&'static __Registration> {
    let mut models: Vec<_> = __Registration::all().collect();
    models.sort_unstable_by_key(|model| model.path);
    models.dedup_by_key(|model| model.path);

    let matches: Vec<_> = models
        .iter()
        .filter(|model| {
            model.path == name || model.path.ends_with(&format!("::{name}")) || model.name().eq_ignore_ascii_case(name)
        })
        .copied()
        .collect();
    match matches.as_slice() {
        [model] => Some(model),
        [] => {
            let mut names: Vec<_> = models.iter().map(|model| model.name()).collect();
            names.dedup();
            console.error(if names.is_empty() {
                format!("there's no model named `{name}`; the application has no models")
            } else {
                format!(
                    "there's no model named `{name}`; the application's models are {}",
                    names.join(", ")
                )
            });
            None
        }
        several => {
            let paths: Vec<_> = several.iter().map(|model| model.path).collect();
            console.error(format!(
                "`{name}` names {} models: {}; pass the one you mean by its path",
                paths.len(),
                paths.join(", ")
            ));
            None
        }
    }
}

/// A column of the model, its table, or both.
struct Described<'a> {
    name: &'a str,
    /// The struct field that holds the column, or `None` when only the table has it.
    field: Option<&'static str>,
    rust_type: Option<&'static str>,
    /// The table's type for the column, or `None` when the table doesn't have it.
    database_type: Option<&'a str>,
    nullable: bool,
    key: bool,
    required: bool,
    auto_increment: bool,
}

impl Described<'_> {
    fn attributes(&self) -> Vec<&'static str> {
        let mut attributes = Vec::new();
        if self.key {
            attributes.push("key");
        }
        if self.auto_increment {
            attributes.push("autoincrement");
        }
        if self.nullable {
            attributes.push("nullable");
        }
        if self.required {
            attributes.push("required");
        }
        if self.field.is_none() {
            attributes.push("not in the model");
        }
        attributes
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "column": self.name,
            "field": self.field,
            "rust_type": self.rust_type,
            "database_type": self.database_type,
            "nullable": self.nullable,
            "key": self.key,
            "required": self.required,
            "auto_increment": self.auto_increment,
        })
    }
}

/// The model's columns in field order, then the table's columns that the model doesn't map.
fn columns<'a>(model: &__Registration, description: &'a __Description, table: &'a [Column]) -> Vec<Described<'a>> {
    let mut described: Vec<_> = description
        .columns
        .iter()
        .map(|&(name, field, required)| {
            let rust_type = model
                .fields
                .iter()
                .find(|(candidate, _)| *candidate == field)
                .map(|(_, ty)| *ty);
            let database = table.iter().find(|column| column.name == name);
            Described {
                name,
                field: Some(field),
                rust_type,
                database_type: database.map(|column| column.type_name.as_str()),
                nullable: database.map_or_else(
                    || rust_type.is_some_and(|ty| ty.starts_with("Option<")),
                    |column| column.nullable,
                ),
                key: name == description.key,
                required,
                auto_increment: database.is_some_and(|column| column.auto_increment),
            }
        })
        .collect();
    for column in table {
        if !description.columns.iter().any(|(name, ..)| *name == column.name) {
            described.push(Described {
                name: &column.name,
                field: None,
                rust_type: None,
                database_type: Some(&column.type_name),
                nullable: column.nullable,
                key: false,
                required: false,
                auto_increment: column.auto_increment,
            });
        }
    }
    described
}
