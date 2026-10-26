# File storage

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [S3-compatible disks](#s3-compatible-disks)
- [Reads, writes, and metadata](#reads-writes-and-metadata)
- [Uploaded files](#uploaded-files)
- [Copying and moving](#copying-and-moving)
- [Read-through disks](#read-through-disks)
- [URLs and HTTP responses](#urls-and-http-responses)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Laravel Omega stores files on named local and S3-compatible disks. `laravel::storage` uses the default disk. `storage::disk` selects a configured disk:

```rust
use laravel::storage;

storage::put("reports/monthly.csv", "name,total\nTaylor,42\n").await?;
let contents = storage::get("reports/monthly.csv").await?;
let disk = storage::disk("documents")?;
```

URL, download, and directory helpers also use `config.filesystems.default`. For example, `storage::temporary_url(...)` uses the same disk as `storage::get(...)`. `storage::disk("name")?` still selects a disk explicitly.

Operations return `Result`. Reading a missing file returns an error. `exists` returns `false` for a missing file, but returns an error for permission or connection failures.

Disk handles can be cloned and belong to one application. `storage::manager()` returns that application's `StorageManager`, which is also available through dependency injection.

Storage operations run in an application context, including when you use an injected manager or keep a disk handle. Handlers and commands already have that context. Tests can use `Application::scope`.

<a name="configuration"></a>
## Configuration

`config.filesystems` contains the default disk name and disk definitions. `Filesystems::from_env` reads `FILESYSTEM_DISK` and adds an `s3` definition from AWS environment settings. The default local disks are:

| Disk | Root | HTTP mount | Access |
| --- | --- | --- | --- |
| `local` | `storage/app/private` | `/storage/private/local` | Signed URLs |
| `public` | `storage/app/public` | `/storage` | Public downloads |

Relative local roots resolve against the application base path. A mount is the URL path where Omega serves a disk's files. A new local disk has no mount unless its configuration includes `.mount(...)`:

```rust
use laravel::config::filesystems::LocalDisk;

config.filesystems.add_disk(
	"documents",
	LocalDisk::new("storage/app/documents").mount("/documents"),
);

config.filesystems.add_disk(
	"images",
	LocalDisk::new("storage/app/images").mount("/images").public(),
);
```

Each mount must have a unique path other than `/`. The longest matching mount wins. For example, `/storage/private/local/invoice.pdf` belongs to the private disk, not the public disk mounted at `/storage`.

URL generation returns an error if a file's URL would point into another disk's mount. Explicit application routes take precedence over disk mounts. No symbolic link is required.

Disk paths are relative to the disk's root, such as `reports/annual.pdf`. They are not paths on the host filesystem. Omega rejects absolute paths, `..` segments, and backslashes. Local operations cannot follow symbolic links outside the configured root. The `.omega-storage-` filename prefix is reserved for temporary files used during writes.

`storage::build` creates a disk without adding it to the named configuration. These local disks cannot generate file URLs, but application handlers can return their [download responses](#urls-and-http-responses).

<a name="s3-compatible-disks"></a>
### S3-compatible disks

S3 disks require the `s3` Cargo feature, a bucket, and a signing region. The endpoint is optional for AWS S3. Other S3-compatible services use their own endpoint:

```rust
use laravel::config::filesystems::S3Disk;

let mut disk = S3Disk::new("documents", "us-east-1");
disk.endpoint = Some("https://objects.example.com".into());
disk.path_style = true;
disk.public_url = Some("https://cdn.example.com/documents".into());
config.filesystems.add_disk("s3", disk);
```

Without explicit credentials, the AWS SDK finds credentials through its default provider chain. `S3Credentials` accepts an access key, a secret key, and an optional session token. Configuration debug output hides these credentials. Looking up a disk does not open a network connection.

`S3Disk::from_env` reads `AWS_BUCKET`, `AWS_DEFAULT_REGION`, `AWS_ENDPOINT`, `AWS_URL`, `AWS_USE_PATH_STYLE_ENDPOINT`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and `AWS_SESSION_TOKEN`. The default signing region is `us-east-1`. Looking up this disk requires a nonempty bucket name.

Bucket policies and CDN configuration control public access. Omega does not send object access control lists, or ACLs, and has no per-file visibility methods. Generating a public URL does not make a private file public.

<a name="reads-writes-and-metadata"></a>
## Reads, writes, and metadata

`put` writes bytes or a string. `get` reads a file into memory and returns its bytes. `json::<T>` reads and deserializes a JSON file.

By default, `get` and `json` return an error for files larger than 8 MiB. `get_with_limit` accepts a different limit for one read. `read_stream` and `write_stream` transfer files without holding the whole file in memory:

```rust
let source = storage::disk("source")?;
let destination = storage::disk("destination")?;
let file = source.read_stream("export.csv").await?;
destination.write_stream("export.csv", file.stream).await?;
```

A stream can return an error after the read or write has started. Local writes replace the destination only after all bytes have been written successfully.

On Unix, local writes publish files with mode `0644` on public disks, so a web server running as another user can read them. On other disks, files get mode `0600`.

Local storage uses `laravel::task::spawn_blocking` for synchronous filesystem work, preserving the application context and tracing span. Once a blocking operation starts, cancelling the request cannot stop that operation. For example, a directory deletion can finish after the caller stops waiting.

S3 writes upload large files in 8 MiB parts, with at most 10,000 parts per file. That limits a streaming upload to about 78 GiB. Omega tries to abort failed uploads, but a process crash can leave unfinished uploads in the bucket. A bucket lifecycle rule can remove those unfinished uploads automatically.

`metadata` returns the file's size, its content type if known, and its modification time if available. `size`, `mime_type`, and `last_modified` return those values individually. A MIME type does not prove that the contents are valid or safe.

`files` and `directories` list a directory's immediate children. `all_files` and `all_directories` also include its subdirectories. Each method returns a stream of names that can return an error while being read. S3 listings fetch one page at a time. S3 represents directories as shared path prefixes, not directories on a filesystem.

The default-disk listing helpers return `Result<EntryStream>`. The first `?` checks disk configuration. Reading the stream can return a separate listing error:

```rust
use laravel::stream::TryStreamExt;

let files: Vec<String> = storage::files("reports")?.try_collect().await?;
```

`make_directory` creates a directory or S3 directory marker. `delete_directory` removes the directory and its contents. `delete` removes one file and succeeds if the file is already absent.

<a name="uploaded-files"></a>
## Uploaded files

`UploadedFile::store` and `store_as` copy an upload to a disk. The request can still use the original temporary file afterward:

```rust
let avatar = request.file("avatar").ok_or_else(|| laravel::abort(422))?;
let path = avatar.store("avatars").disk("public").await?;
let path = avatar.store_as("avatars", "profile.png").disk("public").await?;
```

`store` generates a filename and adds an extension when Omega recognizes the file's contents. `store_as` uses your filename. Both return a path relative to the disk's root. Neither uses the browser's filename automatically. `Disk::put_file` and `put_file_as` provide the same operations on a disk handle.

<a name="copying-and-moving"></a>
## Copying and moving

`copy` and `move_to` copy or move a file within one disk. `copy_to_disk` and `move_to_disk` transfer a file to another disk:

```rust
let source = storage::disk("legacy")?;
let destination = storage::disk("s3")?;

source.copy_to_disk(&destination, "reports/annual.pdf").await?;
source.move_to_disk(&destination, "reports/annual.pdf")
	.to("archive/annual.pdf")
	.await?;
```

Moving a file within a local disk renames the file and keeps its metadata. Other transfers copy the file's bytes but may not preserve all of its metadata. Compatible S3 disks ask the storage service to copy the file directly when possible. Other transfers stream through the application.

A move between buckets copies the file first, then deletes the original. If the copy fails, Omega leaves the original in place. If the copy succeeds but deletion fails, both copies remain.

<a name="read-through-disks"></a>
## Read-through disks

A read-through disk reads from two named disks. It checks the primary disk first and uses the fallback when the primary has no file:

```rust
use laravel::config::filesystems::ReadThroughDisk;

config.filesystems.add_disk("assets", ReadThroughDisk::new("s3", "legacy"));
```

By default, reading a fallback file also copies it to the primary. This is called promotion. If the file exists on the primary but cannot be read, the read returns an error rather than trying the fallback.

During promotion, Omega first saves the fallback contents to a temporary file, then copies them to the primary. `read_stream` waits for this work to finish before returning its stream. The temporary file avoids holding the entire contents in memory.

If copying to the primary fails, the read still returns the fallback contents by default. `.throw_on_promotion_failure()` makes that failure an error. `.without_promotion()` disables the copy entirely. The disk keeps this choice in its `promotion` field, a `laravel::config::filesystems::Promotion`. `ReadThroughDisk::new` sets `Promotion::BestEffort`, `throw_on_promotion_failure` sets `Promotion::Required`, and `without_promotion` sets `Promotion::Disabled`.

| Operation | Destination |
| --- | --- |
| Write | Primary |
| List or create a directory | Primary only |
| Existence or metadata | Primary, then fallback, without copying |
| Public or temporary download URL | Primary if the file exists there, otherwise fallback. No copy |
| Temporary upload URL | Primary |
| Delete a file or directory | Fallback first, then primary |

Listings include only the primary disk. Deleting from both disks prevents an old fallback file from reappearing on the next read. If an operation fails after changing one disk, Omega does not undo that change.

`copy` writes the new file to the primary without promoting the original path. `move_to` moves the primary file if it exists. Otherwise, it copies the fallback file to the new primary path. It then deletes the original fallback file if present.

Transfers to another disk read through the source disk normally, including promotion.

<a name="urls-and-http-responses"></a>
## URLs and HTTP responses

`url` returns a public file URL. It is async because a read-through disk may need to check which disk has the file:

```rust
let url = storage::disk("public")?.url("avatars/photo.png").await?;
```

`storage::url(path).await?` uses the configured default disk, which must support public URLs. `storage::temporary_url`, `temporary_upload_url`, `download`, and `response` also have default-disk helpers with the same arguments as their `Disk` methods.

For the default public disk, this returns an application URL such as `https://example.com/storage/avatars/photo.png`. Omega serves the file through its mount and URL-encodes the filename.

Private files use temporary URLs:

```rust
use std::time::Duration;

let disk = storage::disk("local")?;
let url = disk.temporary_url("invoice.pdf", Duration::from_secs(300)).await?;
let upload = disk.temporary_upload_url("incoming/file.bin", Duration::from_secs(300)).await?;
```

Local temporary URLs contain an expiry time, an operation, and a signature made with the application key. A download URL cannot be used to upload a file, or the reverse.

Anyone with the URL can use it until it expires. The application is responsible for checking the user's permission before issuing it. Upload requests must use the returned method and headers unchanged. Local PUT requests stream to disk, so the global [`LimitUploads`](middleware.md#body-size) limit applies to them whatever their content type. That limit is 16 MB by default. Local PUT requests replace the destination only after the write succeeds.

S3 temporary URLs send the browser directly to the S3 endpoint, which must be reachable by the browser. Replacing the hostname with a CDN hostname invalidates the signature.

An application handler can check permission on every download before returning `disk.download("invoice.pdf").await?`. The response supports `.name("Invoice.pdf")` and `.content_type("application/pdf")`. `disk.response(...)` sends the file inline instead of as a download.

These responses support HEAD requests and requests for a single range of bytes. Browsers use byte ranges for actions such as seeking in a video. Local disks seek to the requested position. S3 disks request only the selected bytes, after checking the object's size and ETag. If the object changes before S3 reads it, the request fails rather than returning bytes with incorrect range headers.

Read-through disks still read and discard the bytes before the requested range. When promotion is enabled, they copy the complete file to the primary disk, even for a range request.

<a name="testing"></a>
## Testing

`storage::fake` replaces a named disk with an isolated temporary local directory, even when the configured disk uses S3. Fakes must be installed before any disk handles are resolved:

```rust
let disk = storage::fake("public")?;
// Send the application's upload request...
disk.assert_exists("avatars/profile.png").await;
disk.assert_contents("report.txt", "expected contents").await;
disk.assert_missing("removed.txt").await;
```

A fake of a disk without a mount, such as an S3 disk, still generates URLs. `url` returns an application URL under the disk's name, such as `https://example.com/s3/avatars/photo.png`. Temporary URLs add `expires` and `operation` parameters but no signature. The application does not serve any of these URLs.

Each fake belongs to one application. Separate test applications do not share files. Installing a fake after disk resolution returns an error, so existing handles cannot accidentally keep writing to real storage.
