# File Storage

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [The public disk](#the-public-disk)
    - [S3-compatible disks](#s3-compatible-disks)
    - [Read-through disks](#read-through-disks)
- [Obtaining disk instances](#obtaining-disk-instances)
    - [On-demand disks](#on-demand-disks)
- [Retrieving files](#retrieving-files)
    - [Downloading files](#downloading-files)
    - [File URLs](#file-urls)
    - [Temporary URLs](#temporary-urls)
    - [File metadata](#file-metadata)
- [Storing files](#storing-files)
    - [Streaming large files](#streaming-large-files)
    - [Copying and moving files](#copying-and-moving-files)
    - [File uploads](#file-uploads)
- [Deleting files](#deleting-files)
- [Directories](#directories)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Applications store many kinds of files: user avatars, generated invoices, and nightly report exports. The `laravel::storage` module provides a unified API for both local filesystems and S3-compatible object storage, so your code reads and writes files identically whether they live on your server or in the cloud. Once you enable Laravel's `s3` feature, switching from local storage in development to S3 in production requires only updating your `.env` file.

<a name="configuration"></a>
## Configuration

Files live on named disks, where each disk maps to either a local directory or an S3-compatible bucket. The `FILESYSTEM_DISK` environment variable selects the default disk used by top-level functions in `laravel::storage`. Laravel configures three disks out of the box:

| Disk | Location | Access |
| --- | --- | --- |
| `local` | `storage/app/private` (default disk). | Your handlers and [temporary URLs](#temporary-urls). |
| `public` | `storage/app/public`. | Publicly downloadable from `/storage`. |
| `s3` | Bucket configured via `AWS_*` variables. | Controlled by your bucket policy. |

Most applications only need these built-in disks. To add another disk, create a `src/config/filesystems.rs` [configuration file](configuration.md#config-files) starting from `Filesystems::from_env` and register your disk. Local disk roots are resolved relative to your application's base path:

```rust
// src/config/filesystems.rs
use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::config::{self, Env};

#[config::section]
fn filesystems(env: &Env) -> Filesystems {
    let mut filesystems = Filesystems::from_env(env);

    filesystems.add_disk("documents", LocalDisk::new("storage/app/documents"));

    filesystems
}
```

Register the module in `src/config/mod.rs`:

```rust
mod filesystems;
```

<a name="the-public-disk"></a>
### The public disk

The `public` disk stores files intended to be publicly accessible, such as user avatars. Laravel serves its files directly at `/storage`, so a file stored at `avatars/1.png` is served at `https://example.com/storage/avatars/1.png` with no symbolic link required.

Custom local disks are not served over HTTP until you assign a mount path. With only a mount path, files can only be downloaded via [temporary URLs](#temporary-urls). Chain `.public()` to allow direct public downloads as well:

```rust
filesystems.add_disk(
    "images",
    LocalDisk::new("storage/app/images").mount("/images").public(),
);

filesystems.add_disk(
    "documents",
    LocalDisk::new("storage/app/documents").mount("/documents"),
);
```

If one of your application routes matches the same path as a disk mount, your route takes precedence.

<a name="s3-compatible-disks"></a>
### S3-compatible disks

To store files in Amazon S3 or any S3-compatible object store, enable Laravel's `s3` Cargo feature in `Cargo.toml`:

```toml
[dependencies]
laravel-rust = { version = "1", features = ["s3"] }
```

Next, set the `AWS_*` variables in your `.env` file. If you omit the access key and secret, the disk falls back to the AWS SDK's default credential chain, such as an EC2 or ECS IAM role:

```ini
FILESYSTEM_DISK=s3

AWS_ACCESS_KEY_ID=your-key
AWS_SECRET_ACCESS_KEY=your-secret
AWS_DEFAULT_REGION=us-east-1
AWS_BUCKET=your-bucket
```

The `s3` disk works with any S3-compatible service, including [Laravel Cloud Object Storage](https://laravel.com/cloud/docs/resources/object-storage), Cloudflare R2, DigitalOcean Spaces, and MinIO. Set `AWS_ENDPOINT` to your provider's endpoint, and enable `AWS_USE_PATH_STYLE_ENDPOINT` for providers such as MinIO that require path-style URLs:

```ini
AWS_ENDPOINT=https://objects.example.com
AWS_USE_PATH_STYLE_ENDPOINT=true
AWS_URL=https://cdn.example.com
```

`AWS_URL` sets the base URL for [public file URLs](#file-urls), such as a CDN domain. Your bucket's policy controls whether files are publicly readable; Laravel never alters object ACLs, so generating a public URL for a private bucket does not expose the file.

To configure an additional S3 bucket, add an `S3Disk` in `src/config/filesystems.rs`:

```rust
use laravel::config::filesystems::S3Disk;

let mut documents = S3Disk::new("acme-documents", "eu-west-1");
documents.public_url = Some("https://documents.example.com".into());

filesystems.add_disk("documents", documents);
```

<a name="read-through-disks"></a>
### Read-through disks

When migrating files from one disk to another (such as moving from local storage to S3), a read-through disk lets your application stay online during the transition. Reads check the primary disk first and fall back to the secondary disk on a miss, while writes always target the primary disk:

```rust
use laravel::config::filesystems::ReadThroughDisk;

filesystems.add_disk("uploads", ReadThroughDisk::new("s3", "local"));
```

By default, when a read hits the fallback disk, Laravel copies the file to the primary disk so future reads are served from there. If that promotion copy fails, the read still succeeds unless you chain `.throw_on_promotion_failure()`. To disable automatic promotion altogether, chain `.without_promotion()`.

Deleting a file removes it from both disks so stale copies cannot resurface from the fallback.

<a name="obtaining-disk-instances"></a>
## Obtaining disk instances

Top-level functions in `laravel::storage` operate on your default disk. For example, this handler writes a CSV report to the default disk:

```rust
use laravel::prelude::*;
use laravel::storage;

pub async fn store() -> laravel::Result<Redirect> {
    storage::put("reports/monthly.csv", "name,total\nTaylor,42\n").await?;

    Ok(Redirect::back())
}
```

To target a specific disk, pass its name to `storage::disk`, which returns a disk handle with the same methods:

```rust
storage::disk("s3")?
    .put("reports/monthly.csv", "name,total\nTaylor,42\n")
    .await?;
```

Storage functions work anywhere your application runs, including handlers, console commands, and queued jobs. Paths are relative to the disk's root, so `reports/monthly.csv` on the `local` disk maps to `storage/app/private/reports/monthly.csv`. Paths starting with `/` or containing `..` segments are rejected with `storage::InvalidPath`.

<a name="on-demand-disks"></a>
### On-demand disks

When you need a disk that isn't defined in your configuration (such as a directory passed to a console command), build one dynamically with `storage::build`:

```rust
use laravel::config::filesystems::LocalDisk;
use laravel::storage;

let imports = storage::build(LocalDisk::new("/var/imports"))?;

let orders = imports.get("orders.csv").await?;
```

On-demand disks have no HTTP mount and cannot generate URLs, though they can still serve [downloads](#downloading-files).

<a name="retrieving-files"></a>
## Retrieving files

Use `storage::get` to read a file's bytes, or `storage::json` to deserialize a JSON file into any type implementing `Deserialize`:

```rust
use laravel::storage;

let contents = storage::get("reports/monthly.csv").await?;

let settings: serde_json::Value = storage::json("settings.json").await?;
```

Because `get` and `json` buffer the entire file in memory, they reject files larger than 8 MiB with `storage::TooLarge`. For larger files, raise the limit with `get_with_limit(path, bytes)` or [stream the file](#streaming-large-files) instead.

Check whether a file exists with `storage::exists` or `storage::missing`:

```rust
if storage::exists("reports/monthly.csv").await? {
    // ...
}
```

Reading a missing file returns `storage::NotFound`. Returning that error directly from a handler produces a `500` response, since missing internal files usually indicate a bug. When a request specifies the filename, convert `NotFound` into a `404`:

```rust
use laravel::prelude::*;
use laravel::storage::{self, Bytes, NotFound};

pub async fn show(Params(name): Params<String>) -> laravel::Result<Bytes> {
    match storage::get(&format!("reports/{name}")).await {
        Err(error) if error.is::<NotFound>() => Err(laravel::abort(404)),
        contents => contents,
    }
}
```

<a name="downloading-files"></a>
### Downloading files

Return `storage::download` from a handler to prompt the browser to save a file. By default, the browser uses the path's filename; chain `.name(..)` to customize it. To display a file inline in the browser (such as a PDF or image), use `storage::response` instead. Both return `404` if the file does not exist:

```rust
use laravel::prelude::*;
use laravel::storage::{self, FileResponse};

use crate::models::User;

pub async fn invoice(
    user: Authenticated<User>,
    Params(id): Params<u64>,
) -> laravel::Result<FileResponse> {
    // Verify that the user is authorized to view this invoice...

    Ok(storage::download(&format!("invoices/{id}.pdf"))?.name("Invoice.pdf"))
}
```

Because downloads pass through your handler, you can authorize every request. Use `download` for private files such as invoices rather than exposing a public URL.

<a name="file-urls"></a>
### File URLs

Call `url` to get a file's public URL on the `public` disk, a custom local disk marked with `.public()`, or an S3 disk:

```rust
use laravel::storage;

let url = storage::disk("public")?.url("avatars/1.png").await?;
```

On the `public` disk, this returns `https://example.com/storage/avatars/1.png`. On an S3 disk, it uses `AWS_URL` if configured, or the bucket's URL otherwise.

<a name="temporary-urls"></a>
### Temporary URLs

To grant time-limited access to a private file, generate a signed temporary URL. Anyone holding the URL can download the file until it expires, so verify authorization before issuing one:

```rust
use laravel::prelude::*;
use laravel::storage;

let url = storage::temporary_url("invoices/1.pdf", 5.minutes()).await?;
```

On a local disk, Laravel signs the URL with `APP_KEY` and serves it from the disk's [mount](#the-public-disk). On S3, the presigned URL directs the browser straight to your bucket.

You can also let browsers upload directly to a disk (avoiding routing large files like videos through your application server on S3) using `temporary_upload_url`, which returns the signed URL, HTTP method, and required headers:

```rust
let upload = storage::temporary_upload_url("incoming/video.mp4", 5.minutes()).await?;

// Send upload.url, upload.method, and upload.headers to the browser...
```

<a name="file-metadata"></a>
### File metadata

Use `size`, `last_modified`, and `mime_type` to inspect individual attributes, or `metadata` to retrieve all three in one call:

```rust
use laravel::storage;

let bytes = storage::size("reports/monthly.csv").await?;

let modified = storage::last_modified("reports/monthly.csv").await?;
```

Because MIME types are inferred from the filename or reported by the storage backend rather than inspecting file bytes, do not rely on `mime_type` for security validation.

<a name="storing-files"></a>
## Storing files

Use `storage::put` to write a file, replacing any existing file at that path. It accepts owned or borrowed strings and byte slices. For example, this stores a CSV string and an avatar fetched via the [HTTP client](http-client.md):

```rust
use laravel::http::client;
use laravel::storage;

storage::put("reports/monthly.csv", "name,total\nTaylor,42\n").await?;

let avatar = client::get("https://example.com/avatars/taylor.png")
    .ensure_successful()
    .await?;

storage::put("avatars/1.png", avatar.bytes()).await?;
```

<a name="streaming-large-files"></a>
### Streaming large files

`put` holds the full file in memory. For large files such as videos or database exports, use `write_stream` to stream chunks directly to storage as they arrive:

```rust
use laravel::http::client;
use laravel::storage;
use laravel::stream::TryStreamExt;

let export = client::get("https://partner.example.com/exports/orders.csv")
    .stream()
    .await?;

let chunks = export.chunks().map_err(laravel::Error::from);

storage::disk("s3")?
    .write_stream("exports/orders.csv", Box::pin(chunks))
    .await?;
```

To stream a file out of storage in chunks, call `read_stream`. Its `stream` field yields the file's bytes, which you can pipe directly into `write_stream` on another disk.

<a name="copying-and-moving-files"></a>
### Copying and moving files

Use `copy` and `move_to` to copy or move files within a single disk, or `copy_to_disk` and `move_to_disk` to transfer files across disks (chaining `.to(..)` to rename the destination path):

```rust
use laravel::storage;

storage::copy("reports/annual.pdf", "archive/annual.pdf").await?;

let local = storage::disk("local")?;
let s3 = storage::disk("s3")?;

local.copy_to_disk(&s3, "reports/annual.pdf").await?;

local
    .move_to_disk(&s3, "reports/annual.pdf")
    .to("archive/annual.pdf")
    .await?;
```

Moving a file across disks copies it first and deletes the original only if the copy succeeds.

<a name="file-uploads"></a>
### File uploads

User uploads such as avatars and documents arrive as `UploadedFile` fields on a [validated form](validation.md#files). Call `.store(directory)` to save the file under a randomly generated filename with an extension derived from its contents. `store` returns the stored path so you can persist it in your database:

```rust
use laravel::http::UploadedFile;
use laravel::prelude::*;

#[laravel::form]
#[validate(authenticated)]
pub struct UpdateAvatar {
    #[validate(required, image, max_kilobytes = 2048)]
    avatar: UploadedFile,
}

pub async fn update(Valid(form): Valid<UpdateAvatar>) -> laravel::Result<Redirect> {
    let path = form.avatar.store("avatars").disk("public").await?;

    // Save the path on the user...

    Ok(Redirect::back())
}
```

Omitting `.disk(..)` writes to your default disk. To choose the filename yourself, use `store_as`. For example, this handler names each avatar after the user's ID:

```rust
use laravel::prelude::*;

use crate::models::User;

pub async fn update(
    user: Authenticated<User>,
    Valid(form): Valid<UpdateAvatar>,
) -> laravel::Result<Redirect> {
    let extension = form.avatar.extension().unwrap_or("png");

    form.avatar
        .store_as("avatars", format!("{}.{extension}", user.id))
        .disk("public")
        .await?;

    Ok(Redirect::back())
}
```

`extension()` inspects the file's contents rather than the client-supplied filename, so after the `image` validation rule passes, it is guaranteed to be a valid image extension such as `png` or `jpg`.

Never pass `client_name` to `store_as`, since users control that value and could overwrite another user's file. To learn more about inspecting uploaded files, check out the [file uploads](requests.md#files) section of the requests guide.

<a name="deleting-files"></a>
## Deleting files

Use `storage::delete` to remove a file. Deleting a path that does not exist succeeds without error:

```rust
use laravel::storage;

storage::delete("avatars/1.png").await?;
```

<a name="directories"></a>
## Directories

Use `files` to list files in a directory and `all_files` to include files in nested subdirectories. Similarly, `directories` and `all_directories` list subdirectories and nested subdirectories. Each returns a stream of paths that you can collect with `try_collect`:

```rust
use laravel::storage;
use laravel::stream::TryStreamExt;

let reports: Vec<String> = storage::files("reports")?.try_collect().await?;
```

Use `make_directory` to create a directory and `delete_directory` to delete a directory along with all of its contents:

```rust
storage::make_directory("reports/2026").await?;

storage::delete_directory("reports/2025").await?;
```

<a name="testing"></a>
## Testing

Call `storage::fake` at the start of a test to replace any disk (including `s3`) with an isolated, empty temporary directory for the duration of the test:

```rust
use laravel::http::client::Attachment;
use laravel::model::create;
use laravel::storage;
use laravel::testing::prelude::*;

use app::models::User;

#[laravel::test]
async fn users_can_upload_an_avatar(app: Application) -> laravel::Result<()> {
    let disk = storage::fake("public")?;

    let user = create!(User {
        name: "Taylor",
        email: "taylor@laravel.com",
        password: "password",
    })
    .await?;

    app.post("/avatar")
        .acting_as(&user)
        .attach("avatar", Attachment::from_path("tests/fixtures/avatar.png"))
        .await
        .assert_redirect();

    disk.assert_exists(&format!("avatars/{}.png", user.id)).await;

    Ok(())
}
```

The returned fake also provides `assert_missing` and `assert_contents` for verifying file absence or exact bytes. Each test's fake is isolated to its own application, so concurrent tests never share files. You can learn more about building test requests in the [testing guide](testing.md).
