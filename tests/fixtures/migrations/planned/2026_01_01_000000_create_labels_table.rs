use laravel::Result;
use laravel::db::MigrationPlan;

pub fn migrate(plan: &mut MigrationPlan<'_>) -> Result<()> {
    plan.create("labels", |table| {
        table.id();
        table.string("name").unique();
    })
}
