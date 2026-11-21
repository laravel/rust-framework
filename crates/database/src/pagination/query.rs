//! Paginating a query that has no model, from [`db::table`](crate::db::table).

use super::{CursorPaginator, Paginate, Paginator, SimplePaginator};
use crate::db::{Builder, FromRow, read};

impl Builder {
    /// Count the matching rows, then fetch the requested page of `per_page` rows, mapped with
    /// [`FromRow`]. The page comes from the current request's `page` query parameter, and a page
    /// size of 0 is 1. When nothing matches, it runs only the count. Order the query, so each row
    /// appears on one page.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// #[derive(db::FromRow, serde::Serialize)]
    /// struct User { id: i64, name: String }
    ///
    /// let users = db::table("users").filter(col("active").eq(true)).order_by("name").paginate::<User>(15).await?;
    /// let admins = db::table("users").order_by("name").paginate::<User>(15).page_name("admins").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn paginate<T: FromRow + Send + 'static>(&self, per_page: u64) -> Paginate<Paginator<T>> {
        let query = self.clone().called_at(self.call_site());
        super::paginate(query, per_page, |page| Box::pin(page.get::<T>()))
    }

    /// Fetch the requested page of `per_page` rows, mapped with [`FromRow`], without counting every
    /// matching row. It fetches one row more than the page holds, to learn whether another page
    /// follows. The page comes from the request as for [`Self::paginate`].
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn simple_paginate<T: FromRow + Send + 'static>(&self, per_page: u64) -> Paginate<SimplePaginator<T>> {
        let query = self.clone().called_at(self.call_site());
        super::simple_paginate(query, per_page, |page| Box::pin(page.get::<T>()))
    }

    /// Fetch the page of `per_page` rows after the current request's `cursor` query parameter,
    /// mapped with [`FromRow`]. A page's cursor holds the ordered columns' values of its last row,
    /// so the next page starts after that row without counting or skipping rows. Rows inserted
    /// while a reader pages through the results don't shift the pages.
    ///
    /// Order the query by columns that together hold a different value for each row and can't be
    /// NULL, such as `created_at` and then `id`, and select those columns. An ordered column may be
    /// a select alias. A missing cursor, and text that isn't a cursor of this ordering, is the
    /// first page.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// #[derive(db::FromRow, serde::Serialize)]
    /// struct Post { id: i64, title: String }
    ///
    /// let posts = db::table("posts").order_by(col("id").desc()).cursor_paginate::<Post>(15).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the query has no `order_by`, orders by an expression that isn't a column or an
    /// alias, doesn't select an ordered column, or has a `union`, and when a fetched row holds NULL
    /// in an ordered column. Also fails when the connection can't be resolved, or on query or
    /// mapping errors.
    #[track_caller]
    pub fn cursor_paginate<T: FromRow + Send + 'static>(&self, per_page: u64) -> Paginate<CursorPaginator<T>> {
        let query = self.clone().called_at(self.call_site());
        let connection = self.connection_name();
        super::cursor_paginate(
            query,
            per_page,
            |page| Box::pin(page.into_query().select()),
            move |rows| Box::pin(async move { rows.iter().map(|row| read(row, connection.as_ref())).collect() }),
        )
    }
}
