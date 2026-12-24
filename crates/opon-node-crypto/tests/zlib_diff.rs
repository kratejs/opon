//! Compares the codecs with those of the `node` on PATH, in both directions.
//! Without a `node` there is nothing to compare with, and the tests pass.

use std::io::Write as _;
use std::process::{Command, Stdio};

use opon_node_crypto::compress::*;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js/zlib.cjs");

fn node(args: &[&str], input: &str) -> Option<String> {
    let mut child = Command::new("node")
        .args(["--no-warnings", "--expose-internals", SCRIPT])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "node failed");
    Some(String::from_utf8(out.stdout).unwrap())
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    if b.is_empty() {
        return "-".into();
    }
    let digit = |n: u8| char::from(b"0123456789abcdef"[n as usize]);
    b.iter()
        .flat_map(|x| [digit(x >> 4), digit(x & 15)])
        .collect()
}

fn decoder(kind: &str, dictionary: Vec<u8>, reject: bool) -> Box<dyn Codec> {
    let mode = match kind {
        "brotli" => return Box::new(BrotliDecoder::new(&[], &dictionary).unwrap()),
        "zstd" => return Box::new(ZstdDecompress::new(&[], &dictionary, reject).unwrap()),
        "inflate" => ZlibMode::Inflate,
        "gunzip" => ZlibMode::Gunzip,
        "inflateraw" => ZlibMode::InflateRaw,
        _ => ZlibMode::Unzip,
    };
    let options = ZlibOptions {
        dictionary,
        reject_garbage_after_end: reject,
        ..Default::default()
    };
    Box::new(Zlib::new(mode, options))
}

/// What `lib/zlib.js` does with one chunk.
fn chunk(
    codec: &mut dyn Codec,
    flush: u32,
    mut input: &[u8],
    size: usize,
    out: &mut Vec<u8>,
) -> Result<usize, CodecError> {
    loop {
        let mut buf = vec![0; size];
        let left = codec.write(flush, input, &mut buf)?;
        out.extend_from_slice(&buf[..size - left.avail_out]);
        input = &input[input.len() - left.avail_in..];
        if left.avail_out != 0 {
            return Ok(left.avail_in);
        }
    }
}

fn replay(seed: &str) {
    let Some(cases) = node(&["make", seed, "400"], "") else {
        return;
    };
    let (mut bad, mut total) = (Vec::new(), 0);
    for line in cases.lines() {
        total += 1;
        let f: Vec<&str> = line.split('\t').collect();
        let (step, size): (usize, usize) = (f[3].parse().unwrap(), f[4].parse().unwrap());
        let z = unhex(f[5]);
        let mut codec = decoder(f[0], unhex(f[1]), f[2] == "1");
        let finish = if matches!(f[0], "brotli" | "zstd") {
            2
        } else {
            4
        };
        let (mut out, mut at) = (Vec::new(), 0);
        let end = loop {
            let last = at + step >= z.len();
            let piece = &z[at.min(z.len())..z.len().min(at + step)];
            match chunk(
                &mut *codec,
                if last { finish } else { 0 },
                piece,
                size,
                &mut out,
            ) {
                Err(e) => break format!("{}|{}|{}", e.message, e.errno, e.code),
                Ok(left) if last || left != 0 => break format!("left {left}"),
                Ok(_) => at += step,
            }
        };
        let error = !end.starts_with("left");
        // Damage may be noticed at another place, and be called something else.
        let damaged = |e: &str| {
            ["corruption", "checksum_wrong", "dstSize", "unexpected end"]
                .iter()
                .any(|x| e.contains(x))
        };
        let same = if error {
            // How much came out before an error is a matter of buffering.
            // Without a checksum it may even go through.
            end == f[8] || f[0] == "zstd" && damaged(&end) && (damaged(f[8]) || f[9] == "1")
        } else {
            end == f[8] && out.len() == f[6].parse::<usize>().unwrap() && {
                use md5::Digest as _;
                hex(&md5::Md5::digest(&out)) == f[7]
            }
        };
        if !same {
            bad.push(format!(
                "{} dict={} reject={} step={step} size={size} z={}..({}) node: {} {} / here: {} {end}",
                f[0], f[1].len() / 2, f[2], &f[5][..f[5].len().min(60)], z.len(), f[6], f[8], out.len(),
            ));
        }
    }
    println!("seed {seed}: {total} cases, {} differ", bad.len());
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

#[test]
fn decompression_like_node_1() {
    replay("1");
}

#[test]
fn decompression_like_node_2() {
    replay("77");
}

#[test]
fn decompression_like_node_3() {
    replay("4242");
}

fn sample(n: usize, how: usize) -> Vec<u8> {
    let mut x = 88172645463325252u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    (0..n)
        .map(|i| match how {
            0 => next() as u8,
            1 => b"the quick brown fox "[i % 20] ^ u8::from(next() % 50 == 0),
            _ => b'a' + (next() % 5) as u8,
        })
        .collect()
}

fn node_reads(what: &str) {
    let mut lines = String::new();
    let mut add =
        |kind: &str, note: String, mut codec: Box<dyn Codec>, dict: &[u8], data: &[u8]| {
            let (flush, finish) = if matches!(kind, "brotli" | "zstd") {
                (1, 2)
            } else {
                (2, 4)
            };
            for size in [64, 20000] {
                let mut out = Vec::new();
                let (a, b) = data.split_at(data.len() / 3);
                chunk(&mut *codec, flush, a, size, &mut out).unwrap();
                chunk(&mut *codec, 0, &b[..b.len() / 2], size, &mut out).unwrap();
                chunk(&mut *codec, finish, &b[b.len() / 2..], size, &mut out).unwrap();
                lines += &format!(
                    "{kind}\t{}\t{}\t{}\t{note}/{size}\n",
                    hex(dict),
                    hex(&out),
                    hex(data)
                );
                codec.reset().unwrap();
            }
        };
    let mut samples = Vec::new();
    for (n, how) in [
        (0, 0),
        (1, 0),
        (300, 1),
        (40_000, 0),
        (40_000, 1),
        (150_000, 2),
    ] {
        samples.push((format!("n{n} how{how}"), sample(n, how)));
    }
    // Blocks that do not compress between others that do.
    let mixed = [
        sample(200_000, 1),
        sample(300_000, 0),
        sample(300_000, 2),
        sample(140_000, 0),
    ];
    samples.push(("mixed".into(), [&mixed[..], &mixed[..2]].concat().concat()));
    for (name, data) in &samples {
        for dict in [Vec::new(), sample(600, 1), sample(5000, 2)] {
            for level in [0, 1, 6, 9] {
                let note = format!("{name} level{level} dict{}", dict.len());
                let codec: Box<dyn Codec> = match what {
                    "brotli" => {
                        let mut p = vec![u32::MAX; 9];
                        p[1] = level as u32 / 2 + 1;
                        Box::new(BrotliEncoder::new(&p, &dict).unwrap())
                    }
                    "zstd" => {
                        let mut p = vec![u32::MAX; 300];
                        p[100] = level as u32 * 2 + 1;
                        p[201] = u32::from(level != 1);
                        Box::new(ZstdCompress::new(&p, None, &dict).unwrap())
                    }
                    _ => {
                        let options = ZlibOptions {
                            level,
                            dictionary: dict.clone(),
                            ..Default::default()
                        };
                        let mode = match what {
                            "inflate" => ZlibMode::Deflate,
                            "inflateraw" => ZlibMode::DeflateRaw,
                            _ if !dict.is_empty() => continue,
                            _ => ZlibMode::Gzip,
                        };
                        Box::new(Zlib::new(mode, options))
                    }
                };
                add(what, note, codec, &dict, data);
            }
        }
    }
    // And the decoders here must agree.
    for line in lines.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let finish = if matches!(what, "brotli" | "zstd") {
            2
        } else {
            4
        };
        let out = run_to_end(
            &mut *decoder(what, unhex(f[1]), false),
            finish,
            &unhex(f[2]),
            1 << 30,
        );
        assert!(out == Ok(Some(unhex(f[3]))), "{} is not read here", f[4]);
    }
    if let Some(answer) = node(&["check"], &lines) {
        assert!(answer.trim_end().ends_with("bad 0"), "{answer}");
        println!("{what}: {answer}");
    }
}

#[test]
fn node_reads_zlib() {
    node_reads("inflate");
}

#[test]
fn node_reads_raw_and_gzip() {
    node_reads("inflateraw");
    node_reads("gunzip");
}

#[test]
fn node_reads_brotli() {
    node_reads("brotli");
}

#[test]
fn node_reads_zstd() {
    node_reads("zstd");
}

/// What Node's test-zlib-zstd.js asks of levels.
#[test]
fn higher_levels_compress_more() {
    let words =
        b"alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu".split(|b| *b == b' ');
    let words: Vec<&[u8]> = words.collect();
    let picks = sample(60_000, 0);
    let data: Vec<u8> = picks
        .iter()
        .flat_map(|&p| words[p as usize % words.len()].to_vec())
        .collect();
    let size = |level: u32| {
        let mut p = vec![u32::MAX; 101];
        p[100] = level;
        run_to_end(
            &mut ZstdCompress::new(&p, None, &[]).unwrap(),
            2,
            &data,
            1 << 30,
        )
        .unwrap()
        .unwrap()
        .len()
    };
    let sizes: Vec<usize> = (1..=22).map(size).collect();
    println!("{} -> {sizes:?}", data.len());
    assert!(
        sizes.windows(2).all(|w| w[1] as f64 <= w[0] as f64 * 1.05),
        "{sizes:?}"
    );
    assert!(sizes[0] > sizes[21]);
}
