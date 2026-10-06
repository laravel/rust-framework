# File Storage

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [The Local Disk](#the-local-disk)
    - [The Public Disk](#the-public-disk)
    - [Adding Disks](#adding-disks)
- [Obtaining Disk Instances](#obtaining-disk-instances)
- [Retrieving Files](#retrieving-files)
    - [Downloading Files](#downloading-files)
    - [File URLs](#file-urls)
    - [File Metadata](#file-metadata)
- [Storing Files](#storing-files)
    - [File Uploads](#file-uploads)
    - [File Visibility](#file-visibility)
- [Deleting Files](#deleting-files)
- [Directories](#directories)
- [Paths](#paths)
- [Testing](#testing)
- [Custom Filesystems](#custom-filesystems)

<a name="introduction"></a>
## Introduction

Laravel Omega's file storage gives your application named disks, each keeping files somewhere, behind one API: PHP Laravel's `Storage` facade. Your application writes to `storage::disk("public")` the same way whether the disk is a directory on your server or, with a package, a bucket in the cloud.

```rust
use laravel::storage;

storage::disk("local").put("reports/q3.txt", "Revenue is up.").await?;

let report = storage::disk("local").get("reports/q3.txt").await?;
```

Every operation is async, and returns a `laravel::Result`: a disk that can't do what you asked tells you why, rather than returning `false`.

<a name="configuration"></a>
## Configuration

Your application's disks are the `filesystems` section of its [configuration](configuration.md). A new application has two, both on the local filesystem:

| Disk | Root | URL | Visibility |
| --- | --- | --- | --- |
| `local` | `storage/app/private` | none | private |
| `public` | `storage/app/public` | `APP_URL` and `/storage` | public |

The default disk is `local`, unless `FILESYSTEM_DISK` names another. Roots are in your application's [base path](configuration.md#the-base-path) unless they're absolute, and are made when the first file is written. A `FILESYSTEM_DISK` that doesn't name one of your disks stops your application from starting.

<a name="the-local-disk"></a>
### The Local Disk

The `local` disk is for files your application keeps to itself, such as invoices or exports. Nothing serves them, so give them to users through a handler, which can check who's asking first:

```rust
use laravel::storage;

storage::disk("local").put("invoices/1234.pdf", pdf).await?;
```

<a name="the-public-disk"></a>
### The Public Disk

The `public` disk is for files anyone may see, such as avatars. Its files are in `storage/app/public`, and are served from `public/storage`, a symbolic link to that directory that the `storage:link` command makes:

```shell
cargo run -- storage:link
```

Once the link exists, a file's [URL](#file-urls) is where it's served:

```rust
let url = storage::disk("public").url("avatars/taylor.jpg")?;
// http://localhost/storage/avatars/taylor.jpg
```

`storage:link` makes every link in `config.filesystems.links`, from where the link is to where it leads. `--relative` makes relative links, and `--force` replaces links that exist. `storage:unlink` removes them. Neither ever replaces a file or directory that isn't a link.

<a name="adding-disks"></a>
### Adding Disks

Add disks on the local filesystem in a config file:

```rust
use laravel::config::filesystems::LocalDisk;
use laravel::config::{Config, Env};
use laravel::storage::Visibility;

pub fn configure(config: &mut Config, env: &Env) {
    config.filesystems.disks.insert("backups".into(), LocalDisk::new("/mnt/backups"));
    config.filesystems.disks.insert(
        "media".into(),
        LocalDisk::new("storage/app/media")
            .url("https://media.example.com")
            .visibility(Visibility::Public),
    );
}
```

Disks kept elsewhere, such as S3, come from packages, which implement a [custom filesystem](#custom-filesystems).

<a name="obtaining-disk-instances"></a>
## Obtaining Disk Instances

`storage::disk` gives you a disk by its name, and `storage::default_disk` the default one:

```rust
use laravel::storage;

storage::disk("public").put("avatars/taylor.jpg", contents).await?;

storage::default_disk().put("reports/q3.txt", "Revenue is up.").await?;
```

A `Disk` is cheap to clone, so keep one when you use it a few times. Asking for a disk your application doesn't have is a mistake in the code, so it panics, naming the disk, as using a service that was never registered does.

<a name="retrieving-files"></a>
## Retrieving Files

`get` returns a file's contents, as `Bytes`, or `None` when there's no file. A missing file is often a `404`:

```rust
use laravel::OrAbort;

let contents = storage::disk("local").get("reports/q3.txt").await?.or_abort(404)?;
```

`json` reads a JSON file into a type of yours, or `None` when there's no file:

```rust
let settings: Option<Settings> = storage::disk("local").json("settings.json").await?;
```

To check whether something exists, use `exists`, which is true for a file or a directory, or `missing`. `file_exists` and `directory_exists` are more particular:

```rust
if storage::disk("public").exists("avatars/taylor.jpg").await? {
    // ...
}
```

<a name="downloading-files"></a>
## Downloading Files

`download` returns a [`File` response](responses.md#file-downloads) that makes the user's browser download the file, named after it unless you give it another name. `response` returns one the browser shows, such as an image or a PDF:

```rust
use laravel::http::File;
use laravel::storage;

pub async fn report() -> laravel::Result<File> {
    Ok(storage::disk("local").download("reports/q3.pdf").await?.name("Q3 Report.pdf"))
}

pub async fn invoice() -> laravel::Result<File> {
    storage::disk("local").response("invoices/1234.pdf").await
}
```

As with any `File`, a missing file is a `404`, and conditional and range requests are supported for files on the local filesystem.

<a name="file-urls"></a>
### File URLs

`url` returns a file's URL, from its disk's `url`, which only disks served somewhere have, such as `public`. On a disk without one, such as `local`, it's an error:

```rust
let url = storage::disk("public").url("avatars/taylor.jpg")?;
```

Each segment of the path is encoded for the URL, so a file named `me 1.jpg` is at `.../me%201.jpg`.

<a name="file-metadata"></a>
### File Metadata

| Method | Returns |
| --- | --- |
| `size(path)` | The file's size, in bytes. |
| `last_modified(path)` | When the file was last modified, as a [`Timestamp`](time.md). |
| `mime_type(path)` | The file's content type, such as `image/png`: from its contents when they're a format that's recognized, then from its extension, and otherwise `text/plain` for text and `application/octet-stream`. |
| `metadata(path)` | Whether there's a file or a directory, with its size and when it was modified, or `None`. |
| `path(path)` | Where the file is on the local filesystem, for disks there. |

`size`, `last_modified` and `mime_type` fail with `storage::Error::NotFound` when there's no file.

<a name="storing-files"></a>
## Storing Files

`put` writes a file, replacing it if it exists, and making the directories it's in. It takes anything that converts to `Bytes`, such as a `String`, a `Vec<u8>` or a `&'static str`:

```rust
storage::disk("local").put("reports/q3.txt", "Revenue is up.").await?;
```

Files are written to a temporary file beside them first, then moved into place, so nobody ever reads one half written.

`copy` copies a file, and `rename` moves one, which PHP Laravel calls `move`, a keyword in Rust:

```rust
let disk = storage::disk("local");

disk.copy("reports/q3.txt", "archive/q3.txt").await?;
disk.rename("reports/q4-draft.txt", "reports/q4.txt").await?;
```

<a name="file-uploads"></a>
### File Uploads

Store a [file uploaded](requests.md#files) with a request with `store`, which keeps it in a directory on the default disk and returns its path:

```rust
use laravel::{OrAbort, Request};

pub async fn update_avatar(request: Request) -> laravel::Result<String> {
    let path = request.file("avatar").or_abort(422)?.store("avatars").await?;

    Ok(path)
}
```

The file is named by 40 random letters and digits, with the extension for its contents, whatever the user named it: `avatars/AbC...xyz.png`. To choose its name, use `store_as`. Don't take the name from the user, as `client_name` is:

```rust
let path = avatar.store_as("avatars", &format!("{}.png", user.id)).await?;
```

To store an upload on another disk, use the disk's `put_file` and `put_file_as`:

```rust
let path = storage::disk("public").put_file("avatars", avatar).await?;
```

<a name="file-visibility"></a>
### File Visibility

A disk's files are public or private, as its `visibility` says. On the local filesystem, public files can be read by every user on your server, `0644`, and directories `0755`; private ones only by your application's user, `0600` and `0700`. A disk's directories have its visibility too, so the `local` disk's are private.

`visibility` and `set_visibility` read and change a file's:

```rust
use laravel::storage::Visibility;

storage::disk("public").set_visibility("avatars/taylor.jpg", Visibility::Private).await?;
```

<a name="deleting-files"></a>
## Deleting Files

`delete` deletes a file. Deleting a file that doesn't exist isn't an error, since it's gone either way:

```rust
storage::disk("public").delete("avatars/taylor.jpg").await?;
```

<a name="directories"></a>
## Directories

| Method | Does |
| --- | --- |
| `files(directory)` | The paths of the files in a directory, sorted: `""` for the root. |
| `all_files(directory)` | The same, including the files in its directories. |
| `directories(directory)` | The paths of the directories in a directory, sorted. |
| `all_directories(directory)` | The same, including the directories in them. |
| `make_directory(path)` | Makes a directory, and those it's in. |
| `delete_directory(path)` | Deletes a directory, and everything in it. |

```rust
for path in storage::disk("local").all_files("reports").await? {
    // reports/2026/q3.txt, ...
}
```

A directory that doesn't exist has no files. Symbolic links aren't listed, since they could lead out of the disk.

<a name="paths"></a>
## Paths

Paths are relative to the disk's root, whatever their leading `/`. `.` and `..` are resolved and `\` is `/`, so `/photos/old/../me.jpg` is `photos/me.jpg`. A path that steps out of the root, such as `../.env`, is a `storage::Error::OutsideRoot`, and one with control characters, such as a null byte, a `storage::Error::InvalidPath`, so a user's input can't reach another file. Validate input that names files all the same.

<a name="testing"></a>
## Testing

`fake_storage` replaces a disk with an empty one in a temporary directory of its own, for one application, and returns it, so you can make assertions about what your application stored:

```rust
use laravel::Application;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn avatars_can_be_uploaded(app: Application) {
    let disk = app.fake_storage("public");

    app.post("/avatar")
        .attach("avatar", "me.png", png())
        .await
        .assert_ok();

    disk.assert_count("avatars", 1);
}
```

The fake keeps the disk's URL and visibility, and its files are removed with the application. Each fake has a directory of its own, so tests running at the same time never see each other's files.

The fake is a `Disk` too, so you can put files on it before a request, and read them after:

| Assertion | Asserts |
| --- | --- |
| `assert_exists(path)` | There's a file or a directory at the path. |
| `assert_exists_with(path, contents)` | There's a file at the path, with the contents. |
| `assert_missing(path)` | There's nothing at the path. |
| `assert_count(directory, count)` | How many files a directory has, not counting those in its directories. |
| `assert_directory_empty(directory)` | A directory has no files, in it or its directories. |
| `assert_empty()` | The disk has no files. |

<a name="custom-filesystems"></a>
## Custom Filesystems

A package adds disks kept elsewhere, such as S3, by implementing the `storage::Filesystem` trait: a few methods to read, write, list, copy and delete files by path, with `url` and `local_path` for disks that have them. `Disk` builds the rest of its API on them. Paths are already [normalized](#paths) when your filesystem gets them.

Add its disks in your provider's [`disks` hook](providers.md#the-disks-method), usually from a config section of the package's own:

```rust
use laravel::config::Config;
use laravel::foundation::ServiceProvider;
use laravel::storage::Disks;

impl ServiceProvider for S3ServiceProvider {
    fn disks(&self, disks: &mut Disks, config: &Config) {
        let s3 = config.section::<S3Config>();

        disks.add("s3", S3::new(&s3.bucket, &s3.region));
    }
}
```

The application's disks from `config.filesystems` are added first, so a disk added here by the same name replaces one. Your application can add disks with `with_disks` in `src/app.rs`, which runs after every provider.
