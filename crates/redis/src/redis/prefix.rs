//! Adds a connection's prefix to the keys of the commands sent on it, as Laravel's PHP Redis clients add their
//! `prefix` option.
//!
//! A command's keys are found by its name, from the table in [`keys`]. A command the table doesn't list is sent as
//! it is. Only keys and channels get the prefix. Replies, such as the names that `KEYS` and `SCAN` return, keep it.

use ::redis::{Arg, Cmd, Pipeline};

/// The command with the prefix added to its keys, or `None` when there's no prefix or the command has no keys to
/// change.
pub(super) fn command(prefix: &str, cmd: &Cmd) -> Option<Cmd> {
    if prefix.is_empty() {
        return None;
    }

    let mut args = arguments(cmd);
    let keys = keys(&args);
    if keys.is_empty() {
        return None;
    }
    for index in keys {
        args[index] = [prefix.as_bytes(), args[index].as_slice()].concat();
    }

    let mut prefixed = Cmd::new();
    prefixed.arg(&args).set_no_response(cmd.is_no_response());

    Some(prefixed)
}

/// The pipeline with the prefix added to its commands' keys, or `None` when none of them changes.
pub(super) fn pipeline(prefix: &str, pipeline: &Pipeline) -> Option<Pipeline> {
    let commands: Vec<Option<Cmd>> = pipeline.cmd_iter().map(|cmd| command(prefix, cmd)).collect();
    if commands.iter().all(Option::is_none) {
        return None;
    }

    let mut prefixed = ::redis::pipe();
    if pipeline.is_transaction() {
        prefixed.atomic();
    }
    for (cmd, changed) in pipeline.cmd_iter().zip(commands) {
        prefixed.add_command(changed.unwrap_or_else(|| cmd.clone()));
    }

    Some(prefixed)
}

/// The channels or patterns of a subscription, with the prefix added.
pub(super) fn topics(prefix: &str, topics: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    topics
        .into_iter()
        .map(|topic| [prefix.as_bytes(), topic.as_slice()].concat())
        .collect()
}

/// A command's arguments, its name first. A scan's cursor is only in the packed command, so a command that has one
/// is read back from it.
fn arguments(cmd: &Cmd) -> Vec<Vec<u8>> {
    let simple: Option<Vec<Vec<u8>>> = cmd
        .args_iter()
        .map(|arg| match arg {
            Arg::Simple(arg) => Some(arg.to_vec()),
            _ => None,
        })
        .collect();

    simple.unwrap_or_else(|| unpack(&cmd.get_packed_command()))
}

/// The arguments of a packed command: an array of bulk strings, such as `*2\r\n$3\r\nGET\r\n$4\r\nname\r\n`.
fn unpack(packed: &[u8]) -> Vec<Vec<u8>> {
    fn number(packed: &[u8], at: &mut usize) -> Option<usize> {
        let end = *at + packed.get(*at..)?.windows(2).position(|window| window == b"\r\n")?;
        let number = std::str::from_utf8(packed.get(*at + 1..end)?).ok()?.parse().ok()?;
        *at = end + 2;
        Some(number)
    }

    let mut at = 0;
    let mut args = Vec::new();
    let Some(count) = number(packed, &mut at) else {
        return args;
    };
    for _ in 0..count {
        let Some(length) = number(packed, &mut at) else {
            break;
        };
        let Some(arg) = packed.get(at..at + length) else {
            break;
        };
        args.push(arg.to_vec());
        at += length + 2;
    }

    args
}

/// Where a command's keys are among its arguments.
enum Keys {
    /// The first argument, such as `GET key`.
    First,
    /// The second argument, after a subcommand, such as `OBJECT ENCODING key`.
    Second,
    /// The first two arguments, such as `RENAME key newkey`.
    FirstTwo,
    /// Every argument, such as `DEL key [key ...]`.
    All,
    /// Every argument but the last, such as `BLPOP key [key ...] timeout`.
    AllButLast,
    /// Every argument from the second, such as `BITOP AND destkey key [key ...]`.
    AllButFirst,
    /// Every other argument, starting with the first, such as `MSET key value [key value ...]`.
    Pairs,
    /// The first argument counts the key and value pairs that follow it, as in `MSETEX numkeys key value [...]`.
    CountedPairs,
    /// The argument at this position counts the keys that follow it, such as `EVAL script numkeys key [key ...]`.
    Counted(usize),
    /// The first argument, then a count of the keys that follow it, such as `ZUNIONSTORE destination numkeys key`.
    FirstThenCounted,
    /// The first half of the arguments after `STREAMS`, such as `XREAD STREAMS key [key ...] id [id ...]`.
    Streams,
    /// The first argument, and the values of the `STORE`, `BY` and `GET` options, as in `SORT`.
    Sort,
    /// The first argument, and the values of the `STORE` and `STOREDIST` options, which start at this position,
    /// as in `GEORADIUS`.
    GeoRadius(usize),
    /// The pattern of the `MATCH` option, as in `SCAN`.
    Scan,
    /// The key, unless it's empty, and the keys after `KEYS`, as in `MIGRATE host port key db timeout`.
    Migrate,
    /// The pattern or channels after a subcommand, as in `PUBSUB NUMSUB channel [channel ...]`.
    PubSub,
}

/// A command's options from `start`, by their lowercase names, each with the position of its first value. `takes`
/// lists the options that take values, and how many, so a value is never read as an option. The walk stops at an
/// option that takes `usize::MAX` values, which is the rest of the command.
fn options(args: &[Vec<u8>], start: usize, takes: &[(&'static str, usize)]) -> Vec<(&'static str, usize)> {
    let mut found = Vec::new();
    let mut index = start;
    while index < args.len() {
        let option = takes
            .iter()
            .find(|(name, _)| args[index].eq_ignore_ascii_case(name.as_bytes()));
        match option {
            Some(&(name, values)) => {
                found.push((name, index + 1));
                if values == usize::MAX {
                    break;
                }
                index += 1 + values;
            }
            None => index += 1,
        }
    }

    found
}

/// The positions of a command's keys among its arguments, where the command's name is at 0.
fn keys(args: &[Vec<u8>]) -> Vec<usize> {
    let Some(name) = args.first().and_then(|name| std::str::from_utf8(name).ok()) else {
        return Vec::new();
    };
    let Some(keys) = spec(&name.to_ascii_lowercase()) else {
        return Vec::new();
    };

    let last = args.len();
    let values = |start: usize, takes: &[(&'static str, usize)], keyed: &[&str]| {
        options(args, start, takes)
            .into_iter()
            .filter(|(name, _)| keyed.contains(name))
            .map(|(_, index)| index)
            .collect::<Vec<_>>()
    };
    let counted = |at: usize| {
        let count: usize = args
            .get(at)
            .and_then(|count| std::str::from_utf8(count).ok()?.parse().ok())
            .unwrap_or(0);
        (at + 1..(at + 1 + count).min(last)).collect::<Vec<_>>()
    };

    let positions: Vec<usize> = match keys {
        Keys::First => vec![1],
        Keys::Second => {
            let subcommand = args.get(1).map(|subcommand| subcommand.to_ascii_lowercase());
            match subcommand.as_deref() {
                Some(b"help") => Vec::new(),
                Some(b"usage") => vec![2],
                _ if name.eq_ignore_ascii_case("memory") => Vec::new(),
                _ => vec![2],
            }
        }
        Keys::FirstTwo => vec![1, 2],
        Keys::All => (1..last).collect(),
        Keys::AllButLast => (1..last.saturating_sub(1)).collect(),
        Keys::AllButFirst => (2..last).collect(),
        Keys::Pairs => (1..last).step_by(2).collect(),
        Keys::CountedPairs => counted(1).into_iter().map(|index| 2 * index - 2).collect(),
        Keys::Counted(at) => counted(at),
        Keys::FirstThenCounted => std::iter::once(1).chain(counted(2)).collect(),
        Keys::Streams => {
            let takes = [
                ("group", 2),
                ("count", 1),
                ("block", 1),
                ("claim", 1),
                ("streams", usize::MAX),
            ];
            values(1, &takes, &["streams"])
                .first()
                .map(|&start| (start..start + (last - start) / 2).collect())
                .unwrap_or_default()
        }
        Keys::Sort => {
            let takes = [("by", 1), ("limit", 2), ("get", 1), ("store", 1)];
            let gets = values(2, &takes, &["get"])
                .into_iter()
                .filter(|&index| args.get(index).is_some_and(|arg| arg != b"#"));
            std::iter::once(1)
                .chain(values(2, &takes, &["by", "store"]))
                .chain(gets)
                .collect()
        }
        Keys::GeoRadius(start) => {
            let takes = [("count", 1), ("store", 1), ("storedist", 1)];
            std::iter::once(1)
                .chain(values(start, &takes, &["store", "storedist"]))
                .collect()
        }
        Keys::Scan => values(2, &[("match", 1), ("count", 1), ("type", 1)], &["match"]),
        Keys::Migrate => {
            let takes = [("auth", 1), ("auth2", 2), ("keys", usize::MAX)];
            let named = args.get(3).is_some_and(|key| !key.is_empty()).then_some(3);
            let listed = values(6, &takes, &["keys"]).first().map_or(0..0, |&start| start..last);
            named.into_iter().chain(listed).collect()
        }
        Keys::PubSub => match args.get(1).map(|subcommand| subcommand.to_ascii_lowercase()).as_deref() {
            Some(b"channels" | b"shardchannels") => vec![2],
            Some(b"numsub" | b"shardnumsub") => (2..last).collect(),
            _ => Vec::new(),
        },
    };

    positions.into_iter().filter(|&index| index < last).collect()
}

/// Where a command's keys are, by its lowercase name, or `None` for a command without keys or one that isn't
/// listed.
fn spec(name: &str) -> Option<Keys> {
    Some(match name {
        "append" | "bitcount" | "bitfield" | "bitfield_ro" | "bitpos" | "decr" | "decrby" | "dump" | "expire"
        | "expireat" | "expiretime" | "get" | "getbit" | "getdel" | "getex" | "getrange" | "getset" | "incr"
        | "incrby" | "incrbyfloat" | "keys" | "persist" | "pexpire" | "pexpireat" | "pexpiretime" | "psetex"
        | "pttl" | "restore" | "set" | "setbit" | "setex" | "setnx" | "setrange" | "strlen" | "ttl" | "type"
        | "hdel" | "hexists" | "hexpire" | "hexpireat" | "hexpiretime" | "hget" | "hgetall" | "hgetdel" | "hgetex"
        | "hincrby" | "hincrbyfloat" | "hkeys" | "hlen" | "hmget" | "hmset" | "hpersist" | "hpexpire"
        | "hpexpireat" | "hpexpiretime" | "hpttl" | "hrandfield" | "hscan" | "hset" | "hsetex" | "hsetnx"
        | "hstrlen" | "httl" | "hvals" | "lindex" | "linsert" | "llen" | "lpop" | "lpos" | "lpush" | "lpushx"
        | "lrange" | "lrem" | "lset" | "ltrim" | "rpop" | "rpush" | "rpushx" | "sadd" | "scard" | "sismember"
        | "smembers" | "smismember" | "spop" | "srandmember" | "srem" | "sscan" | "zadd" | "zcard" | "zcount"
        | "zincrby" | "zlexcount" | "zmscore" | "zpopmax" | "zpopmin" | "zrandmember" | "zrange" | "zrangebylex"
        | "zrangebyscore" | "zrank" | "zrem" | "zremrangebylex" | "zremrangebyrank" | "zremrangebyscore"
        | "zrevrange" | "zrevrangebylex" | "zrevrangebyscore" | "zrevrank" | "zscan" | "zscore" | "pfadd"
        | "geoadd" | "geodist" | "geohash" | "geopos" | "geosearch" | "xack" | "xadd" | "xautoclaim" | "xclaim"
        | "xdel" | "xlen" | "xpending" | "xrange" | "xrevrange" | "xsetid" | "xtrim" | "publish" | "spublish"
        | "delex" | "digest" | "increx" | "move" | "substr" | "xackdel" | "xcfgset" | "xdelex" | "xnack" | "vadd"
        | "vcard" | "vdim" | "vemb" | "vgetattr" | "vinfo" | "vlinks" | "vrandmember" | "vrem" | "vsetattr"
        | "vsim" => Keys::First,
        "object" | "memory" | "xinfo" | "xgroup" => Keys::Second,
        "rename" | "renamenx" | "copy" | "rpoplpush" | "brpoplpush" | "lmove" | "blmove" | "smove" | "lcs"
        | "geosearchstore" | "zrangestore" => Keys::FirstTwo,
        "del" | "unlink" | "exists" | "touch" | "watch" | "mget" | "sinter" | "sunion" | "sdiff" | "sinterstore"
        | "sunionstore" | "sdiffstore" | "pfcount" | "pfmerge" => Keys::All,
        "blpop" | "brpop" | "bzpopmin" | "bzpopmax" => Keys::AllButLast,
        "bitop" => Keys::AllButFirst,
        "mset" | "msetnx" => Keys::Pairs,
        "msetex" => Keys::CountedPairs,
        "eval" | "evalsha" | "eval_ro" | "evalsha_ro" | "fcall" | "fcall_ro" | "blmpop" | "bzmpop" => Keys::Counted(2),
        "zunion" | "zinter" | "zdiff" | "zintercard" | "sintercard" | "lmpop" | "zmpop" => Keys::Counted(1),
        "zunionstore" | "zinterstore" | "zdiffstore" => Keys::FirstThenCounted,
        "xread" | "xreadgroup" => Keys::Streams,
        "sort" | "sort_ro" => Keys::Sort,
        "georadius" | "georadius_ro" => Keys::GeoRadius(6),
        "georadiusbymember" | "georadiusbymember_ro" => Keys::GeoRadius(5),
        "scan" => Keys::Scan,
        "migrate" => Keys::Migrate,
        "pubsub" => Keys::PubSub,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(cmd: &Cmd) -> Vec<String> {
        cmd.args_iter()
            .map(|arg| match arg {
                Arg::Simple(arg) => String::from_utf8_lossy(arg).into_owned(),
                _ => "cursor".to_owned(),
            })
            .collect()
    }

    fn prefixed(cmd: &Cmd) -> Vec<String> {
        sent(&command("app:", cmd).unwrap_or_else(|| cmd.clone()))
    }

    #[test]
    fn keys_get_the_prefix_and_other_arguments_dont() {
        assert_eq!(prefixed(::redis::cmd("GET").arg("name")), ["GET", "app:name"]);
        assert_eq!(
            prefixed(::redis::cmd("set").arg("name").arg("Taylor").arg("PX").arg(100)),
            ["set", "app:name", "Taylor", "PX", "100"]
        );
        assert_eq!(
            prefixed(::redis::cmd("DEL").arg(&["a", "b"])),
            ["DEL", "app:a", "app:b"]
        );
        assert_eq!(
            prefixed(::redis::cmd("MSET").arg("a").arg(1).arg("b").arg(2)),
            ["MSET", "app:a", "1", "app:b", "2"]
        );
        assert_eq!(
            prefixed(::redis::cmd("BLPOP").arg("a").arg("b").arg(5)),
            ["BLPOP", "app:a", "app:b", "5"]
        );
        assert_eq!(
            prefixed(::redis::cmd("RENAME").arg("a").arg("b")),
            ["RENAME", "app:a", "app:b"]
        );
        assert_eq!(
            prefixed(::redis::cmd("BITOP").arg("AND").arg("d").arg("a")),
            ["BITOP", "AND", "app:d", "app:a"]
        );
        assert_eq!(
            prefixed(::redis::cmd("OBJECT").arg("ENCODING").arg("a")),
            ["OBJECT", "ENCODING", "app:a"]
        );
        assert_eq!(prefixed(::redis::cmd("MEMORY").arg("STATS")), ["MEMORY", "STATS"]);
        assert_eq!(
            prefixed(::redis::cmd("PUBLISH").arg("orders").arg("hi")),
            ["PUBLISH", "app:orders", "hi"]
        );
    }

    #[test]
    fn counted_keys_stop_at_their_count() {
        assert_eq!(
            prefixed(::redis::cmd("EVALSHA").arg("abc").arg(2).arg("a").arg("b").arg("c")),
            ["EVALSHA", "abc", "2", "app:a", "app:b", "c"]
        );
        assert_eq!(
            prefixed(::redis::cmd("EVALSHA").arg("abc").arg(0).arg("c")),
            ["EVALSHA", "abc", "0", "c"]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("ZUNIONSTORE")
                    .arg("d")
                    .arg(2)
                    .arg("a")
                    .arg("b")
                    .arg("WEIGHTS")
                    .arg(1)
                    .arg(2)
            ),
            ["ZUNIONSTORE", "app:d", "2", "app:a", "app:b", "WEIGHTS", "1", "2"]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("XREAD")
                    .arg("COUNT")
                    .arg(1)
                    .arg("STREAMS")
                    .arg("a")
                    .arg("b")
                    .arg(0)
                    .arg(0)
            ),
            ["XREAD", "COUNT", "1", "STREAMS", "app:a", "app:b", "0", "0"]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("SORT")
                    .arg("a")
                    .arg("BY")
                    .arg("w_*")
                    .arg("GET")
                    .arg("#")
                    .arg("STORE")
                    .arg("d")
            ),
            ["SORT", "app:a", "BY", "app:w_*", "GET", "#", "STORE", "app:d"]
        );
    }

    #[test]
    fn option_words_in_keys_and_values_arent_read_as_options() {
        assert_eq!(
            prefixed(
                ::redis::cmd("XREADGROUP")
                    .arg("GROUP")
                    .arg("streams")
                    .arg("worker-1")
                    .arg("STREAMS")
                    .arg("jobs")
                    .arg(">")
            ),
            ["XREADGROUP", "GROUP", "streams", "worker-1", "STREAMS", "app:jobs", ">"]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("XREAD")
                    .arg("COUNT")
                    .arg("streams")
                    .arg("STREAMS")
                    .arg("a")
                    .arg("b")
                    .arg(0)
                    .arg(0)
            ),
            ["XREAD", "COUNT", "streams", "STREAMS", "app:a", "app:b", "0", "0"]
        );
        assert_eq!(
            prefixed(::redis::cmd("SORT").arg("store").arg("LIMIT").arg(0).arg(10)),
            ["SORT", "app:store", "LIMIT", "0", "10"]
        );
        assert_eq!(
            prefixed(::redis::cmd("SORT").arg("a").arg("GET").arg("store").arg("STORE")),
            ["SORT", "app:a", "GET", "app:store", "STORE"]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("GEORADIUSBYMEMBER")
                    .arg("shops")
                    .arg("store")
                    .arg(5)
                    .arg("km")
                    .arg("STORE")
                    .arg("near")
            ),
            [
                "GEORADIUSBYMEMBER",
                "app:shops",
                "store",
                "5",
                "km",
                "STORE",
                "app:near"
            ]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("GEORADIUS")
                    .arg("shops")
                    .arg(1)
                    .arg(2)
                    .arg(5)
                    .arg("km")
                    .arg("COUNT")
                    .arg(3)
                    .arg("STOREDIST")
                    .arg("d")
            ),
            [
                "GEORADIUS",
                "app:shops",
                "1",
                "2",
                "5",
                "km",
                "COUNT",
                "3",
                "STOREDIST",
                "app:d"
            ]
        );
        let mut scan = ::redis::cmd("SCAN");
        scan.cursor_arg(0).arg("TYPE").arg("match").arg("MATCH").arg("u*");
        assert_eq!(prefixed(&scan), ["SCAN", "0", "TYPE", "match", "MATCH", "app:u*"]);
    }

    #[test]
    fn newer_and_raw_commands_get_the_prefix() {
        assert_eq!(
            prefixed(
                ::redis::cmd("MSETEX")
                    .arg(2)
                    .arg("a")
                    .arg(1)
                    .arg("b")
                    .arg(2)
                    .arg("EX")
                    .arg(60)
            ),
            ["MSETEX", "2", "app:a", "1", "app:b", "2", "EX", "60"]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("XACKDEL")
                    .arg("events")
                    .arg("group")
                    .arg("KEEPREF")
                    .arg("IDS")
                    .arg(1)
                    .arg("1-0")
            ),
            ["XACKDEL", "app:events", "group", "KEEPREF", "IDS", "1", "1-0"]
        );
        assert_eq!(
            prefixed(
                ::redis::cmd("MIGRATE")
                    .arg("h")
                    .arg(6379)
                    .arg("")
                    .arg(0)
                    .arg(5)
                    .arg("AUTH")
                    .arg("keys")
                    .arg("KEYS")
                    .arg("a")
                    .arg("b")
            ),
            [
                "MIGRATE", "h", "6379", "", "0", "5", "AUTH", "keys", "KEYS", "app:a", "app:b"
            ]
        );
        assert_eq!(
            prefixed(::redis::cmd("PUBSUB").arg("NUMSUB").arg("orders").arg("refunds")),
            ["PUBSUB", "NUMSUB", "app:orders", "app:refunds"]
        );
        assert_eq!(prefixed(::redis::cmd("PUBSUB").arg("NUMPAT")), ["PUBSUB", "NUMPAT"]);
        assert_eq!(prefixed(::redis::cmd("MOVE").arg("a").arg(2)), ["MOVE", "app:a", "2"]);
    }

    /// Every command that the `redis` crate's typed methods send with keys, from its 1.7.1 source, so a command it
    /// adds without a table entry is caught when the crate is upgraded and this list is refreshed.
    #[test]
    fn the_table_lists_every_typed_command_with_keys() {
        let keyed = [
            "append",
            "bitcount",
            "bitop",
            "blmove",
            "blmpop",
            "blpop",
            "brpop",
            "brpoplpush",
            "bzmpop",
            "bzpopmax",
            "bzpopmin",
            "copy",
            "decrby",
            "del",
            "delex",
            "digest",
            "exists",
            "expire",
            "expireat",
            "expiretime",
            "geoadd",
            "geodist",
            "geohash",
            "geopos",
            "georadius",
            "georadiusbymember",
            "get",
            "getbit",
            "getdel",
            "getex",
            "getrange",
            "getset",
            "hdel",
            "hexists",
            "hexpire",
            "hexpireat",
            "hexpiretime",
            "hget",
            "hgetall",
            "hgetdel",
            "hgetex",
            "hkeys",
            "hlen",
            "hmget",
            "hmset",
            "hpersist",
            "hpexpire",
            "hpexpireat",
            "hpexpiretime",
            "hpttl",
            "hscan",
            "hset",
            "hsetex",
            "hsetnx",
            "httl",
            "hvals",
            "increx",
            "keys",
            "lindex",
            "linsert",
            "llen",
            "lmove",
            "lmpop",
            "lpop",
            "lpos",
            "lpush",
            "lpushx",
            "lrange",
            "lrem",
            "lset",
            "ltrim",
            "mget",
            "mset",
            "msetex",
            "msetnx",
            "object",
            "persist",
            "pexpire",
            "pexpireat",
            "pexpiretime",
            "pfadd",
            "pfcount",
            "pfmerge",
            "psetex",
            "pttl",
            "publish",
            "rename",
            "renamenx",
            "rpop",
            "rpoplpush",
            "rpush",
            "rpushx",
            "sadd",
            "scan",
            "scard",
            "sdiff",
            "sdiffstore",
            "set",
            "setbit",
            "setex",
            "setnx",
            "setrange",
            "sinter",
            "sinterstore",
            "sismember",
            "smembers",
            "smismember",
            "smove",
            "spop",
            "spublish",
            "srandmember",
            "srem",
            "sscan",
            "strlen",
            "sunion",
            "sunionstore",
            "ttl",
            "type",
            "unlink",
            "vadd",
            "vcard",
            "vdim",
            "vemb",
            "vgetattr",
            "vinfo",
            "vlinks",
            "vrandmember",
            "vrem",
            "vsetattr",
            "vsim",
            "xack",
            "xackdel",
            "xadd",
            "xautoclaim",
            "xcfgset",
            "xclaim",
            "xdel",
            "xdelex",
            "xgroup",
            "xinfo",
            "xlen",
            "xnack",
            "xpending",
            "xrange",
            "xread",
            "xrevrange",
            "xtrim",
            "zadd",
            "zcard",
            "zcount",
            "zincrby",
            "zinterstore",
            "zlexcount",
            "zmpop",
            "zmscore",
            "zpopmax",
            "zpopmin",
            "zrandmember",
            "zrange",
            "zrangebylex",
            "zrangebyscore",
            "zrank",
            "zrem",
            "zremrangebylex",
            "zremrangebyrank",
            "zremrangebyscore",
            "zrevrange",
            "zrevrangebylex",
            "zrevrangebyscore",
            "zrevrank",
            "zscan",
            "zscore",
            "zunionstore",
        ];
        let unlisted: Vec<_> = keyed.iter().filter(|name| spec(name).is_none()).collect();
        assert!(unlisted.is_empty(), "commands without a table entry: {unlisted:?}");

        for keyless in [
            "acl", "client", "flushall", "flushdb", "hello", "hotkeys", "ping", "script", "info",
        ] {
            assert!(spec(keyless).is_none(), "{keyless} has no keys");
        }
    }

    #[test]
    fn scans_keep_their_cursor_and_match_under_the_prefix() {
        let mut scan = ::redis::cmd("SCAN");
        scan.cursor_arg(42).arg("MATCH").arg("users:*");

        assert_eq!(prefixed(&scan), ["SCAN", "42", "MATCH", "app:users:*"]);
    }

    #[test]
    fn commands_without_keys_and_unlisted_commands_are_left_alone() {
        assert!(command("app:", &::redis::cmd("PING")).is_none());
        assert!(command("app:", ::redis::cmd("CLIENT").arg("SETNAME").arg("worker")).is_none());
        assert!(command("", ::redis::cmd("GET").arg("name")).is_none());
    }

    #[test]
    fn pipelines_keep_their_transaction() {
        let mut transaction = ::redis::pipe();
        transaction.atomic().set("a", 1).ignore().cmd("PING").get("a");

        let prefixed = pipeline("app:", &transaction).unwrap();
        let commands: Vec<_> = prefixed.cmd_iter().map(sent).collect();
        assert!(prefixed.is_transaction());
        assert_eq!(
            commands,
            [vec!["SET", "app:a", "1"], vec!["PING"], vec!["GET", "app:a"]]
        );
        assert!(pipeline("app:", ::redis::pipe().cmd("PING")).is_none());
    }

    #[test]
    fn packed_commands_unpack_to_their_arguments() {
        assert_eq!(
            unpack(b"*2\r\n$3\r\nGET\r\n$4\r\nna\r\n\r\n"),
            [b"GET".to_vec(), b"na\r\n".to_vec()]
        );
        assert!(unpack(b"").is_empty());
    }
}
