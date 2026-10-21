# File storage

Laravel Omega stores files on named local and S3-compatible disks. `laravel::storage` uses the default disk. `storage::disk` selects a configured disk:

```rust
use laravel::storage;

storage::put("reports/monthly.csv", "name,total\nTaylor,42\n").await?;
let contents = storage::get("reports/monthly.csv").await?;
let disk = storage::disk("documents")?;
```

Operations return `Result`. Missing reads are errors. `exists` returns `false` for an absent file, but permission and connection failures remain errors. Disk handles are cloneable and belong to their application. `storage::manager()` also provides the injectable `StorageManager` service.

## Configuration

`config.filesystems` contains the default disk name and disk definitions. `Filesystems::from_env` reads `FILESYSTEM_DISK` and adds an `s3` definition from AWS environment settings. The default local disks are:

| Disk | Root | HTTP mount | Access |
| --- | --- | --- | --- |
| `local` | `storage/app/private` | `/storage/private/local` | Signed URLs |
| `public` | `storage/app/public` | `/storage` | Public downloads |

Relative local roots resolve against the application base path. A new local disk has no HTTP mount until one is configured:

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

Mounts must be unique, non-root URL paths. The longest matching mount wins, so a private mount below a public mount remains private. URL generation rejects keys whose URL would select another disk's nested mount. Explicit application routes take precedence over disk mounts. No symbolic link is required.

Paths passed to a disk are relative keys such as `reports/annual.pdf`, not host filesystem paths. Traversal, absolute paths, and backslashes are rejected. The `.omega-storage-` filename prefix is reserved for unpublished writes. Local operations remain confined to their configured root.

`storage::build` creates an on-demand disk without registering a name. Local URL mounts require a configured, named disk; on-demand local disks can still return download responses from application handlers.

### S3-compatible disks

Enable the `s3` Cargo feature to use S3 disks. Configure a bucket, signing region, and optional endpoint:

```rust
use laravel::config::filesystems::S3Disk;

let mut disk = S3Disk::new("documents", "us-east-1");
disk.endpoint = Some("https://objects.example.com".into());
disk.path_style = true;
disk.public_url = Some("https://cdn.example.com/documents".into());
config.filesystems.add_disk("s3", disk);
```

Without explicit credentials, S3 uses the AWS default credential provider chain. `S3Credentials` supports an access key, secret key, and optional session token. Credentials are omitted from configuration debug output. Disk lookup does not open a network connection.

`S3Disk::from_env` reads `AWS_BUCKET`, `AWS_DEFAULT_REGION`, `AWS_ENDPOINT`, `AWS_URL`, `AWS_USE_PATH_STYLE_ENDPOINT`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and `AWS_SESSION_TOKEN`. The default signing region is `us-east-1`. Set the bucket before resolving the environment-configured `s3` disk.

S3 requests do not send object ACLs. Bucket policies and CDN configuration control public access. A public URL does not grant access to an otherwise private object. There are no per-object visibility methods.

## Reads, writes, and metadata

`put` accepts bytes or a string. `get` returns bytes; `json::<T>` deserializes them. Buffered reads default to an 8 MiB limit; `get_with_limit` sets an explicit limit for one read. Large transfers use `read_stream` and `write_stream`:

```rust
let source = storage::disk("source")?;
let destination = storage::disk("destination")?;
let file = source.read_stream("export.csv").await?;
destination.write_stream("export.csv", file.stream).await?;
```

Streams can fail during consumption. Local writes replace the destination only after the full input succeeds. S3 streams use bounded multipart uploads. Failed uploads are aborted on a best-effort basis; configure bucket lifecycle rules to remove incomplete multipart uploads left by process crashes.

`metadata` returns size, optional content type, and optional modification time. `size`, `mime_type`, and `last_modified` read those individual attributes. A MIME type is metadata, not validation of the file's contents.

`files` and `directories` list immediate children. `all_files` and `all_directories` include descendants. These methods return fallible streams rather than collecting a whole directory or bucket. S3 listings fetch pages as the stream is consumed. S3 directories are object-key prefixes, not host directories.

`make_directory` creates a directory or S3 directory marker. `delete_directory` removes the directory and its contents. `delete` removes one file and succeeds if the file is already absent.

## Uploaded files

Uploads persist without consuming their request-owned temporary file:

```rust
let avatar = request.file("avatar").ok_or_else(|| laravel::abort(422))?;
let path = avatar.store("avatars").disk("public").await?;
let path = avatar.store_as("avatars", "profile.png").disk("public").await?;
```

`store` generates a filename with a content-detected extension when one is available. `store_as` uses the supplied filename. Both return the disk-relative key. Neither uses the browser-supplied filename automatically. `Disk::put_file` and `put_file_as` provide the same operations from a disk handle.

## Copying and moving

`copy` and `move_to` operate within a disk. Cross-disk transfers accept a destination handle:

```rust
let source = storage::disk("legacy")?;
let destination = storage::disk("s3")?;

source.copy_to_disk(&destination, "reports/annual.pdf").await?;
source.move_to_disk(&destination, "reports/annual.pdf")
    .to("archive/annual.pdf")
    .await?;
```

Transfers preserve bytes and use destination defaults. They do not promise to preserve all source metadata. Compatible S3 disks use server-side copy when possible; other transfers stream through the application. Moves delete the source only after the copy succeeds. If deletion fails, both copies can remain. Moves across buckets are not atomic.

## Read-through disks

A read-through disk names its primary and fallback disks:

```rust
use laravel::config::filesystems::ReadThroughDisk;

config.filesystems.add_disk("assets", ReadThroughDisk::new("s3", "legacy"));
```

Reads use the primary when the file exists there. Otherwise, they read the fallback and copy it to the primary. A primary read failure does not trigger fallback. Stream promotion spools to a temporary file before returning, rather than buffering the object in memory.

Promotion failures leave fallback reads usable by default. `.throw_on_promotion_failure()` makes promotion failure an error. `.without_promotion()` disables copying on reads.

| Operation | Destination |
| --- | --- |
| Write | Primary |
| List or create a directory | Primary only |
| Existence or metadata | Primary, then fallback; no promotion |
| Public or temporary download URL | Current reader; no promotion |
| Temporary upload URL | Primary |
| Delete a file or directory | Fallback first, then primary |

Listings are not a merged view of both disks. Deleting from both prevents an old fallback file from reappearing after primary deletion. Partial failures can leave different state on the two disks; operations do not form a distributed transaction.

An in-disk copy writes the destination on the primary without promoting the source. An in-disk move moves the primary source, or copies the fallback source to the primary destination, then removes the fallback source. Cross-disk transfers read through the source disk normally, including promotion.

## URLs and HTTP responses

Public URLs are generated asynchronously because read-through disks may need to select a reader:

```rust
let url = storage::disk("public")?.url("avatars/photo.png").await?;
```

This produces an application URL such as `https://example.com/storage/avatars/photo.png`. The handler serves the file directly. Filenames are URL-encoded.

Private files use temporary URLs:

```rust
use std::time::Duration;

let disk = storage::disk("local")?;
let url = disk.temporary_url("invoice.pdf", Duration::from_secs(300)).await?;
let upload = disk.temporary_upload_url("incoming/file.bin", Duration::from_secs(300)).await?;
```

Local URLs contain an expiry, an operation, and a signature. The application key signs them. Anyone with a valid URL can use its operation until it expires. Authorize the user before issuing the URL. Local PUT requests enforce the application's body limit and publish files only after persistence succeeds. Send the returned upload method and headers unchanged.

S3 temporary URLs go directly to the configured S3 endpoint. That endpoint must be reachable by the client. Do not replace a signed hostname with a CDN hostname after signing.

To authorize every download in your own handler, return `disk.download("invoice.pdf").await?`. The response supports `.name("Invoice.pdf")` and `.content_type("application/pdf")`. `disk.response(...)` sends the file inline. These responses support HEAD and single byte ranges. Remote range responses currently stream past preceding bytes rather than issuing a ranged S3 request.

## Testing

Install a fake before resolving disk handles:

```rust
let disk = storage::fake("public")?;
// Send the application's upload request...
disk.assert_exists("avatars/profile.png").await;
disk.assert_contents("report.txt", "expected contents").await;
disk.assert_missing("removed.txt").await;
```

Fakes use isolated temporary local directories, including when replacing an S3 disk. They belong to one application; separate test applications do not share files. Late installation fails instead of leaving existing handles connected to real storage.
