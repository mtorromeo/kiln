use super::patching::{apply_cart_patch, apply_disc_patch};
use super::*;
use crate::finder::install::patch_io;
use crate::finder::model::jobs::PatchJob;
use crate::finder::model::roms;
use crate::finder::testserver::{Resource, Server};
use crate::finder::torrent::resolve_magnet;

fn http_source(toml: &str) -> Source {
    Folder::from_toml(&format!("format = 1\n[[source]]\n{toml}"))
        .sources
        .remove(0)
}

fn test_ctx(name: &str) -> (transport::Context, Arc<Archives>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("kiln-wire-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let paths = Paths::new(&dir);
    fs::create_dir_all(&paths.cache).unwrap();
    fs::create_dir_all(&paths.tmp).unwrap();
    let http = reqwest::Client::new();
    let credentials: Arc<Credentials> = Arc::default();
    let archives = Arc::new(Archives::new(
        paths.clone(),
        http.clone(),
        credentials.clone(),
    ));
    let ctx = transport::Context {
        paths,
        http,
        session: None,
        credentials,
    };
    (ctx, archives, dir)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

const ROMS: &str = "<pre><a href=\"../\">../</a>\n\
        <a href=\"Homebrew/\">Homebrew/</a>  01-Jan-2024 00:00  -\n\
        <a href=\"A%20(USA).zip\">A (USA).zip</a>  01-Jan-2024 00:00  100\n\
        <a href=\"B%20(Beta).zip\">B (Beta).zip</a>  01-Jan-2024 00:00  200\n\
        <a href=\"notes.txt\">notes.txt</a>  01-Jan-2024 00:00  3\n</pre>";

#[test]
fn catalogues_come_from_listings_indexes_files_and_zips() {
    let server = Server::start();
    server.put("/roms/", Resource::html(ROMS));
    server.put(
        "/roms/Homebrew/",
        Resource::html("<pre><a href=\"C.zip\">C.zip</a> 01-Jan-2024 00:00 7\n</pre>"),
    );
    server.put(
        "/idx/index.tsv",
        Resource::file(
            "#kiln-index 1\nX.zip\t3\nsub/Y.zip\t4\t\t\tHomebrew\nREADME\t1\n".as_bytes(),
        ),
    );
    server.put("/one/Z (World).zip", Resource::file(vec![0u8; 42]));
    server.put(
        "/z.zip",
        Resource::file(crate::finder::torrentzip::tests::zip_with(&[
            ("roms/a.gb", b"aa"),
            ("roms/b.gb", b"bbb"),
            ("other/c.gb", b"c"),
        ])),
    );
    let (ctx, archives, dir) = test_ctx("catalogue");
    runtime().block_on(async {
        let names = async |source: &Source, limit: usize| -> Vec<(String, u64)> {
            let path = index::catalogue_path(&ctx.paths.cache, source);
            index::fetch_catalogue(&ctx, &archives, source, &path, false)
                .await
                .unwrap();
            index::read_catalogue(&path, source, 0, limit)
                .unwrap()
                .unwrap()
                .into_iter()
                .map(|r| (r.name.into_string(), r.size))
                .collect()
        };
        let listing = |extra: &str| {
            http_source(&format!(
                "url = \"{}\"\ninclude = [\"*.zip\"]\nexclude = [\"*(Beta)*\"]\n{extra}",
                server.url("/roms/")
            ))
        };
        assert_eq!(
            names(&listing(""), 100).await,
            [("A (USA).zip".to_owned(), 100)]
        );
        assert_eq!(
            names(&listing("depth = 1"), 100).await,
            [
                ("A (USA).zip".to_owned(), 100),
                ("Homebrew/C.zip".to_owned(), 7)
            ]
        );
        // The row limit stops the read.
        assert_eq!(names(&listing("depth = 1"), 1).await.len(), 1);

        let idx = http_source(&format!(
            "url = \"{}\"\nas = \"index\"\ninclude = [\"*.zip\"]",
            server.url("/idx/index.tsv")
        ));
        assert_eq!(
            names(&idx, 100).await,
            [("X.zip".to_owned(), 3), ("sub/Y.zip".to_owned(), 4)]
        );

        let file = http_source(&format!("url = \"{}\"", server.url("/one/Z%20(World).zip")));
        assert_eq!(names(&file, 100).await, [("Z (World).zip".to_owned(), 42)]);

        let zip = http_source(&format!(
            "url = \"{}\"\nas = \"archive\"\npath = \"roms/\"",
            server.url("/z.zip")
        ));
        assert_eq!(
            names(&zip, 100).await,
            [("a.gb".to_owned(), 2), ("b.gb".to_owned(), 3)]
        );
    });
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_failing_source_keeps_the_others_and_indexes_are_checked_daily() {
    let server = Server::start();
    server.put("/roms/", Resource::html(ROMS));
    let index_v = |rows: &str, etag: &str| Resource {
        etag: Some(etag.into()),
        ..Resource::file(format!("#kiln-index 1\n{rows}").into_bytes())
    };
    server.put("/idx/index.tsv", index_v("X.zip\t3\n", "\"v1\""));
    let (ctx, archives, dir) = test_ctx("partial");
    let folder = Folder::from_toml(&format!(
        "format = 1\n[[source]]\nurl = \"{}\"\ninclude = [\"*.zip\"]\n\
             [[source]]\nurl = \"{}\"\nlabel = \"Gone\"\n\
             [[source]]\nurl = \"{}\"\nas = \"index\"\n",
        server.url("/roms/"),
        server.url("/gone/"),
        server.url("/idx/index.tsv")
    ));
    let names = |index: &Index| -> Vec<String> {
        index.entries.iter().map(|e| e.name.to_string()).collect()
    };
    runtime().block_on(async {
        let load = |mode| index::load(&ctx, &archives, "Roms/GB", &folder, mode, 100);
        let index = load(IndexMode::FetchIfMissing).await.unwrap().unwrap();
        assert_eq!(names(&index), ["A (USA).zip", "B (Beta).zip", "X.zip"]);
        assert_eq!(index.errors.len(), 1, "{:?}", index.errors);
        assert!(index.errors[0].starts_with("Gone: "), "{:?}", index.errors);

        // Checked less than a day ago: the cache is used.
        server.put("/idx/index.tsv", index_v("Y.zip\t4\n", "\"v1\""));
        let index = load(IndexMode::Revalidate).await.unwrap().unwrap();
        assert!(names(&index).contains(&"X.zip".to_owned()));
        let cache = index::catalogue_path(&ctx.paths.cache, &folder.sources[2]);
        let age = |days: u64| {
            fs::File::options()
                .write(true)
                .open(&cache)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(days * 86_400))
                .unwrap();
        };
        // A day later the server says it has not changed.
        age(2);
        let index = load(IndexMode::Revalidate).await.unwrap().unwrap();
        assert!(names(&index).contains(&"X.zip".to_owned()));
        let asked = server
            .requests()
            .into_iter()
            .rev()
            .find(|r| r.path == "/idx/index.tsv")
            .unwrap();
        assert_eq!(
            (
                asked.method.as_str(),
                asked.headers.get("if-none-match").map(String::as_str)
            ),
            ("HEAD", Some("\"v1\""))
        );
        let head = index::catalogue_head(&cache).unwrap();
        assert!(head.checked.elapsed().unwrap() < Duration::from_secs(60));
        // Now it has changed.
        server.put("/idx/index.tsv", index_v("Y.zip\t4\n", "\"v2\""));
        age(2);
        let index = load(IndexMode::Revalidate).await.unwrap().unwrap();
        assert!(names(&index).contains(&"Y.zip".to_owned()));
        assert_eq!(
            index::catalogue_head(&cache).unwrap().version.as_deref(),
            Some("\"v2\"")
        );
        // Only the cache: the failing source still gives its error.
        let index = load(IndexMode::CachedOnly).await.unwrap().unwrap();
        assert_eq!(index.entries.len(), 3);
    });
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_job_of_an_index_row_uses_its_url_and_crc() {
    let server = Server::start();
    let data = b"rom data".to_vec();
    server.put("/files/G.bin", Resource::file(data.clone()));
    let (ctx, archives, dir) = test_ctx("row-url");
    let idx = http_source(&format!(
        "url = \"{}\"\nas = \"index\"",
        server.url("/idx/index.tsv")
    ));
    let part = dir.join("G.part");
    runtime().block_on(async {
        for (crc, ok) in [(crc32fast::hash(&data), true), (0, false)] {
            let job = Job {
                url: Some(server.url("/files/G.bin")),
                crc32: Some(crc),
                ..job(&idx, "G.bin", data.len() as u64)
            };
            let result = run_transport_job(
                ctx.clone(),
                archives.clone(),
                idx.clone(),
                job,
                part.clone(),
                Arc::default(),
                Arc::default(),
            )
            .await;
            assert_eq!(result.is_ok(), ok, "{result:?}");
        }
    });
    assert!(
        !server.requests().iter().any(|r| r.path == "/idx/index.tsv"),
        "the index is not read again"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn patches_without_a_catalogue_match_games_by_stem() {
    let server = Server::start();
    server.put(
        "/patches/",
        Resource::html(
            "<pre><a href=\"Duck%20(World).ips\">Duck (World).ips</a> 1\n\
                 <a href=\"Other.bps\">Other.bps</a> 1\n\
                 <a href=\"Duck%20(World).txt\">Duck (World).txt</a> 1\n</pre>",
        ),
    );
    server.put(
        "/patches/Duck (World).ips",
        Resource::file(b"PATCHEOF".to_vec()),
    );
    let system = RomFolder::by_id("MEGADUCK").unwrap();
    sources::set_test_folder(
        &sources::rom_rel(system),
        Folder::from_toml(&format!(
            "format = 1\n[[patches]]\nurl = \"{}\"\nid = \"ips\"\n",
            server.url("/patches/")
        )),
    );
    let (ctx, archives, dir) = test_ctx("stem");
    runtime().block_on(async {
        patches::load_stem_patches(&ctx, &archives, system, &["Duck (World)".into()], false).await;
        let by_base = patches::by_base(system);
        let found = &by_base["duck (world)"];
        assert_eq!(found.len(), 1);
        let p = found[0];
        assert_eq!(
            (p.base, p.file, p.ext),
            ("Duck (World)", Some("Duck (World).ips"), "ips")
        );
        assert!(p.key().starts_with('f'));
        assert_eq!(
            patches::by_key(system, &p.key()).map(|q| q.base),
            Some(p.base)
        );
        assert!(!by_base.contains_key("other"), "no game has its stem");
        // The patch comes through its table's transport.
        let store = rhdn::Store::new(ctx.paths.clone(), archives.clone());
        let file = store.archive(&ctx, p, &Progress::default()).await.unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"PATCHEOF");
        // The same files again keep the same patches.
        patches::load_stem_patches(&ctx, &archives, system, &["Duck (World)".into()], false).await;
        assert!(std::ptr::eq(patches::by_key(system, &p.key()).unwrap(), p));
    });
    let _ = fs::remove_dir_all(&dir);
}

fn job(source: &Source, name: &str, size: u64) -> Job {
    Job {
        id: 1,
        folder: "Roms/GB".into(),
        source: source.id.clone(),
        name: name.into(),
        size,
        ..Job::default()
    }
}

#[test]
fn transport_jobs_resume_restart_and_check_their_row() {
    let server = Server::start();
    let v1: Vec<u8> = (0..50_000u32).map(|i| (i % 253) as u8).collect();
    let v2: Vec<u8> = (0..60_000u32).map(|i| (i % 241) as u8).collect();
    let versioned = |data: &[u8], etag: &str| Resource {
        etag: Some(etag.into()),
        ..Resource::file(data.to_vec())
    };
    server.put("/roms/sub/G #1.zip", versioned(&v1, "\"one\""));
    let (ctx, archives, dir) = test_ctx("jobs");
    let part = dir.join("part/G.zip.part");
    let run = |source: &Source, job: Job| {
        run_transport_job(
            ctx.clone(),
            archives.clone(),
            source.clone(),
            job,
            part.clone(),
            Arc::default(),
            Arc::default(),
        )
    };
    let listing = http_source(&format!(
        "url = \"{}\"\npath = \"sub/\"",
        server.url("/roms/")
    ));
    runtime().block_on(async {
        // A part file of the same version continues.
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        fs::write(&part, &v1[..20_000]).unwrap();
        fs::write(version_file(&part), "\"one\"").unwrap();
        run(&listing, job(&listing, "G #1.zip", 50_000))
            .await
            .unwrap();
        assert_eq!(fs::read(&part).unwrap(), v1);
        assert!(!version_file(&part).exists());
        let ranged = server
            .requests()
            .into_iter()
            .rev()
            .find(|r| r.method == "GET");
        assert_eq!(
            ranged.unwrap().headers.get("range").map(String::as_str),
            Some("bytes=20000-")
        );

        // The file changed on the server: it starts again from zero.
        server.put("/roms/sub/G #1.zip", versioned(&v2, "\"two\""));
        fs::write(&part, &v1[..20_000]).unwrap();
        fs::write(version_file(&part), "\"one\"").unwrap();
        run(&listing, job(&listing, "G #1.zip", 50_000))
            .await
            .unwrap();
        assert_eq!(fs::read(&part).unwrap(), v2);

        // An index row's CRC-32 is checked, and a bad file removed.
        let crc = crc32fast::hash(&v2);
        for (want, ok) in [(crc, true), (crc ^ 1, false)] {
            server.put(
                "/idx/index.tsv",
                Resource::file(
                    format!("#kiln-index 1\nG.zip\t60000\t../roms/sub/G%20%231.zip\t{want:08x}\n")
                        .into_bytes(),
                ),
            );
            let idx = http_source(&format!(
                "url = \"{}\"\nas = \"index\"",
                server.url("/idx/index.tsv")
            ));
            let _ = fs::remove_file(&part);
            let result = run(&idx, job(&idx, "G.zip", 60_000)).await;
            assert_eq!(result.is_ok(), ok, "{result:?}");
            assert_eq!(part.exists(), ok);
        }

        // A zip source's entry is read by ranges.
        server.put(
            "/z.zip",
            Resource::file(crate::finder::torrentzip::tests::zip_with(&[(
                "roms/a.gb",
                &v1,
            )])),
        );
        let zip = http_source(&format!(
            "url = \"{}\"\nas = \"archive\"\npath = \"roms/\"",
            server.url("/z.zip")
        ));
        run(&zip, job(&zip, "a.gb", 50_000)).await.unwrap();
        assert_eq!(fs::read(&part).unwrap(), v1);
    });
    let _ = fs::remove_dir_all(&dir);
}

fn plan(phase: Phase) -> Plan {
    Plan {
        phase,
        torrent: None,
        patch: false,
        blocked: false,
        yielded: false,
    }
}

fn torrent(t: &str, phase: Phase) -> Plan {
    Plan {
        torrent: Some(t.into()),
        ..plan(phase)
    }
}

const Q: Phase = Phase::Queued;
const RUN: Phase = Phase::Downloading { stalled: false };
const STALLED: Phase = Phase::Downloading { stalled: true };

#[test]
fn downloads_run_up_to_the_limit_one_per_torrent() {
    let plans = [torrent("t1", Q), torrent("t1", Q), plan(Q), plan(Q)];
    let picks = pick(&plans, 2, false);
    assert_eq!(picks.start, [0, 2], "the second job of t1 waits");
    assert_eq!(pick(&plans, 4, false).start, [0, 2, 3]);
    let plans = [torrent("t1", RUN), torrent("t1", Q), plan(Q)];
    assert_eq!(pick(&plans, 1, false), Picks::default());
    assert_eq!(pick(&plans, 3, false).start, [2]);
    // A lower limit stops the downloads after it.
    let plans = [plan(RUN), plan(RUN), plan(RUN)];
    assert_eq!(pick(&plans, 1, false).stop, [1, 2]);
}

#[test]
fn one_install_or_patch_runs_beside_the_downloads() {
    let patch = |blocked| Plan {
        patch: true,
        blocked,
        ..plan(Q)
    };
    let plans = [
        plan(RUN),
        plan(Phase::Downloaded),
        plan(Phase::Downloaded),
        plan(Q),
    ];
    let picks = pick(&plans, 2, false);
    assert_eq!((picks.step, picks.start.clone()), (Some(1), vec![3]));
    assert_eq!(pick(&plans, 2, true).step, None, "a step runs already");
    // A patch waits for the download of its game ahead of it.
    let plans = [plan(RUN), patch(true), patch(false)];
    assert_eq!(pick(&plans, 1, false).step, Some(2));
    // A patch of a torrent waits for a download of the same torrent.
    let plans = [
        torrent("dump", RUN),
        Plan {
            torrent: Some("dump".into()),
            ..patch(false)
        },
    ];
    assert_eq!(pick(&plans, 2, false).step, None);
}

#[test]
fn a_stalled_download_gives_its_turn_once() {
    let plans = [plan(STALLED), plan(Q)];
    let picks = pick(&plans, 1, false);
    assert_eq!((picks.give_way, picks.start.clone()), (Some(0), vec![]));
    // Nobody waits: it keeps its turn.
    assert_eq!(pick(&[plan(STALLED)], 1, false).give_way, None);
    // The job that gave its turn starts after the others.
    let yielded = Plan {
        yielded: true,
        ..plan(Q)
    };
    let plans = [yielded.clone(), plan(Q), plan(RUN)];
    assert_eq!(pick(&plans, 2, false).start, [1]);
    assert_eq!(pick(&plans, 3, false).start, [1, 0]);
    // Only jobs that gave their turn wait: no new give-way.
    let plans = [plan(STALLED), yielded];
    assert_eq!(pick(&plans, 1, false).give_way, None);
    // Failed jobs and jobs whose card is out never run.
    assert_eq!(pick(&[plan(Phase::Idle)], 1, false), Picks::default());
}

#[test]
fn old_downloads_are_cleaned_but_not_the_source_files() {
    let dir = std::env::temp_dir().join(format!("kiln-clean-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".kiln-7")).unwrap();
    fs::write(dir.join(".kiln-7/x.bin"), b"x").unwrap();
    for name in [
        ".kiln.toml",
        ".kiln-patches.tsv",
        ".kiln-5.part",
        ".kiln-5.part.version",
        ".kiln-7.part.head",
        ".kiln-9.part",
        ".kiln-9x",
        "Game.zip",
    ] {
        fs::write(dir.join(name), b"x").unwrap();
    }
    assert_eq!(job_file_id(".kiln-5.part.head"), Some(5));
    assert_eq!(job_file_id(".kiln-7"), Some(7));
    assert_eq!(job_file_id(".kiln.toml"), None);
    assert_eq!(job_file_id(".kiln-9x"), None);
    let queue = dir.join("queue.json");
    let job = Job {
        id: 5,
        ..Job::default()
    };
    fs::write(&queue, serde_json::to_vec(&[job]).unwrap()).unwrap();
    assert_eq!(clean_partials(&queue, &dir, &[9]), 2);
    let mut left: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            ".kiln-5.part",
            ".kiln-5.part.version",
            ".kiln-9.part",
            ".kiln-9x",
            ".kiln-patches.tsv",
            ".kiln.toml",
            "Game.zip",
            "queue.json"
        ]
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_job_takes_its_next_source_in_order() {
    let mut job = Job {
        source: "a".into(),
        size: 1,
        url: Some("https://a/G".into()),
        fallbacks: vec![
            Fallback {
                source: "b".into(),
                size: 2,
                ..Fallback::default()
            },
            Fallback {
                source: "c".into(),
                size: 3,
                crc32: Some(7),
                ..Fallback::default()
            },
        ],
        ..Job::default()
    };
    assert!(job.take_fallback());
    assert_eq!(
        (job.source.as_str(), job.size, job.url.as_deref()),
        ("b", 2, None)
    );
    assert!(job.take_fallback());
    assert_eq!((job.source.as_str(), job.crc32), ("c", Some(7)));
    assert!(!job.take_fallback());
    assert_eq!(job.source, "c");
}

/// Waits for the worker's events until `done` says so, at most 20 s.
fn wait_for(handle: &WorkerHandle, mut done: impl FnMut(&Event) -> bool) -> Vec<Event> {
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < Duration::from_secs(20) {
        for e in handle.drain() {
            let stop = done(&e);
            seen.push(e);
            if stop {
                return seen;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out; events: {seen:?}");
}

/// Runs the worker on a folder of two HTTP sources: the first lacks
/// the file, so the job goes on with the second. A second job, for a
/// card that is out, waits at the end of the queue. The files of the
/// download are in the destination folder and gone once it is there.
#[test]
fn a_job_falls_back_and_installs_in_its_folder() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let server = Server::start();
    server.put(
        "/b/",
        Resource::html("<pre><a href=\"G.bin\">G.bin</a></pre>"),
    );
    server.put("/b/G.bin", Resource::file(b"from b".to_vec()));
    let dir = std::env::temp_dir().join(format!("kiln-worker-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut paths = Paths::new(&dir.join("app"));
    let (sd1, sd2) = (dir.join("sd1"), dir.join("sd2"));
    paths.card_slots = vec![sd1.clone(), sd2.clone()];
    let rel = format!("Test/fallback-{}", std::process::id());
    let folder = Folder::from_toml(&format!(
        "format = 1\n[[source]]\nurl = \"{}\"\nid = \"a\"\n[[source]]\nurl = \"{}\"\nid = \"b\"\n",
        server.url("/a/"),
        server.url("/b/")
    ));
    sources::set_test_folder(&rel, folder);
    let dest = sd1.join(&rel);
    fs::create_dir_all(&dest).unwrap();
    // A file of a job that is not queued.
    fs::write(dest.join(".kiln-1.part"), b"old").unwrap();
    let handle = spawn(paths.clone(), Arc::new(Waker::new().unwrap()), false, 2).unwrap();
    let job = |id, name: &str, card: Option<PathBuf>| Job {
        id,
        folder: rel.clone(),
        source: "a".into(),
        name: name.into(),
        size: 6,
        fallbacks: vec![Fallback {
            source: "b".into(),
            size: 6,
            ..Fallback::default()
        }],
        card,
        ..Job::default()
    };
    handle.send(Command::Enqueue(Box::new(job(
        20,
        "H.bin",
        Some(sd2.clone()),
    ))));
    handle.send(Command::Enqueue(Box::new(job(21, "G.bin", None))));
    let mut installed = false;
    let events = wait_for(&handle, |e| {
        installed |= matches!(e, Event::FileInstalled { name, .. } if name == "G.bin");
        installed && matches!(e, Event::Queue(q) if q.len() == 1)
    });
    assert_eq!(fs::read(dest.join("G.bin")).unwrap(), b"from b");
    let Some(Event::Queue(q)) = events.last() else {
        unreachable!()
    };
    assert_eq!((q[0].job.id, &q[0].state), (20, &JobState::WaitingForCard));
    assert!(
        events.iter().any(|e| matches!(e, Event::Queue(q)
                if q.iter().any(|j| j.job.id == 21 && j.job.source == "b"))),
        "the job went on with source b"
    );
    assert_eq!(
        clean_partials(&paths.queue, &dest, &[]),
        1,
        "the old part file"
    );
    let left: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["G.bin"]);
    handle.send(Command::Cancel(20));
    handle.send(Command::Shutdown);
    wait_for(&handle, |e| matches!(e, Event::Stopped));
    assert!(load_queue(&paths.queue).is_empty());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_queue_of_the_old_format_starts_empty() {
    let dir = std::env::temp_dir().join(format!("kiln-old-queue-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("queue.json");
    let old = r#"[{"id":1,"system":"GBA","source":0,"name":"G.zip","size":1}]"#;
    fs::write(&path, old).unwrap();
    assert!(load_queue(&path).is_empty());
    // A job of this format without the optional fields.
    let new = r#"[{"id":1,"folder":"Roms/GBA","source":"a1","name":"G [H v1]","size":0,
            "patch":{"key":"h6380","file":"x.bps"}}]"#;
    fs::write(&path, new).unwrap();
    let jobs = load_queue(&path);
    let pj = jobs[0].patch.as_ref().unwrap();
    assert_eq!(pj.file, "x.bps");
    assert!(!pj.remove_base);
    assert!(pj.discs.is_empty());
    assert_eq!(
        jobs[0].system().map(|s| s.id),
        sources::system_of("Roms/GBA").map(|s| s.id)
    );
    assert!(jobs[0].fallbacks.is_empty() && !jobs[0].downloaded);
    // The fields of the sources and the download round trip.
    let job = Job {
        id: 3,
        url: Some("https://x/G.zip".into()),
        crc32: Some(0xdead_beef),
        downloaded: true,
        fallbacks: vec![Fallback {
            source: "b".into(),
            size: 4,
            url: None,
            crc32: Some(1),
        }],
        ..Job::default()
    };
    let json = serde_json::to_vec(&[&job]).unwrap();
    fs::write(&path, &json).unwrap();
    assert_eq!(load_queue(&path), [job]);
    fs::remove_dir_all(&dir).ok();
}

/// A magnet link's metadata, resolved over BitTorrent and listed as a
/// `.torrent`. `KILN_TEST_MAGNET` names the link.
/// Network: `KILN_TEST_MAGNET='magnet:?…' cargo test --target x86_64-unknown-linux-gnu resolves_a_magnet -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "resolves a magnet link over BitTorrent"]
async fn resolves_a_magnet() {
    let magnet = std::env::var("KILN_TEST_MAGNET").expect("KILN_TEST_MAGNET is set");
    let dir = std::env::temp_dir().join("kiln-resolve-magnet");
    let session = Session::new_with_opts(dir, session_options())
        .await
        .expect("session starts");
    let torrent = resolve_magnet(&session, &magnet).await.expect("resolves");
    let files = torrent::torrent_files(&torrent).expect("the metadata lists files");
    assert!(!files.is_empty());
}

/// Downloads small discs from the sources and installs real romhacking.net
/// patches on them: on PlayStation an LZMA xdelta, an IPS, and an
/// archive of xdelta variants that only their checksums tell apart; on
/// PC Engine CD an xdelta for its tracks merged in one file; on Mega CD
/// an IPS; on GBA an xdelta. `KILN_PATCH_KEYS` (comma-separated) picks
/// other patches.
/// Network: `cargo test --target x86_64-unknown-linux-gnu patches_a_real_disc -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "downloads discs and patches over BitTorrent"]
async fn patches_a_real_disc() {
    use crate::finder::torrent::rangefetch::{PieceCache, fetch};
    let _ = tracing_subscriber::fmt().try_init();
    let dir = std::env::temp_dir().join("rangefetch-net");
    let sd = dir.join("sd");
    // SAFETY: the test runs alone (--ignored, one test).
    unsafe { std::env::set_var("KILN_SDCARD", &sd) };
    let paths = Paths::new(&dir);
    fs::create_dir_all(&paths.cache).unwrap();
    let http = reqwest::Client::new();
    let session = Session::new_with_opts(paths.tmp.clone(), session_options())
        .await
        .unwrap();
    let archives = Arc::new(Archives::new(
        paths.clone(),
        http.clone(),
        Arc::new(Credentials::default()),
    ));
    let store = rhdn::Store::new(paths.clone(), archives);
    let tctx = transport::Context {
        paths: paths.clone(),
        http: http.clone(),
        session: Some(session.clone()),
        credentials: Arc::default(),
    };
    let keys = std::env::var("KILN_PATCH_KEYS")
        .unwrap_or_else(|_| "h8674,t7078,h3858,t6785,h6144,t5722".to_owned());
    for key in keys.split(',') {
        let system = crate::systems::folders::FOLDERS
            .iter()
            .map(|d| crate::systems::folders::RomFolder::get(d.name))
            .find(|s| patches::by_key(s, key).is_some())
            .expect("a folder of KILN_SOURCES_DIR has the patch");
        let p = patches::by_key(system, key).unwrap();
        let folder = sources::test_folder(system).expect("KILN_SOURCES_DIR is set");
        let source = &folder.sources[0];
        let torrent = fetch_torrent(&paths, &http, None, source, false)
            .await
            .unwrap();
        let files = torrent::torrent_files(&torrent).unwrap();
        let roms = paths.install_dir(system, None);
        fs::create_dir_all(&roms).unwrap();
        let is_disc = system.discs();
        let disc = p.discs.first().map_or(p.base, |d| d.name);
        let installed = if is_disc {
            roms::find_disc_game(&roms, p.base).is_ok()
        } else {
            roms::find_game_file(&roms, p.base).is_some()
        };
        if !installed {
            let want = format!("{}{disc}.zip", source.path);
            let id = files
                .iter()
                .position(|f| f.path == want)
                .unwrap_or_else(|| panic!("{want} in the set"));
            let cache = PieceCache::new(paths.tmp.join("psx-pieces"));
            // The piece cache holds 8 pieces: fetch 6 at a time.
            let chunk = 6 * torrent::torrent_piece_length(&torrent).unwrap();
            let mut zip = Vec::new();
            let mut at = 0;
            while at < files[id].len {
                let len = chunk.min(files[id].len - at);
                let data = fetch(
                    &session,
                    &torrent,
                    id,
                    at,
                    len,
                    &cache,
                    &Progress::default(),
                )
                .await
                .unwrap();
                zip.extend_from_slice(&data);
                at += len;
            }
            let part = roms.join(".kiln-1.part");
            fs::write(&part, &zip).unwrap();
            library::install(
                Some(system),
                &roms,
                &part,
                &roms.join(".kiln-1"),
                &format!("{disc}.zip"),
                source.install,
                None,
            )
            .unwrap();
            let _ = fs::remove_dir_all(paths.tmp.join("psx-pieces"));
        }
        let archive = store.archive(&tctx, p, &Progress::default()).await.unwrap();
        let names = patches::list_patch_files(
            &patches::Unpacker::new(&paths),
            p.archive,
            &archive,
            &p.file_name(),
        )
        .unwrap();
        let choices = if is_disc {
            patches::disc_choices(p, &names)
        } else {
            names
                .into_iter()
                .map(|f| patches::Choice {
                    label: f,
                    discs: Vec::new(),
                })
                .collect()
        };
        eprintln!(
            "{key}: {:?}",
            choices.iter().map(|c| &c.label).collect::<Vec<_>>()
        );
        let mut installed = 0;
        for c in &choices {
            let pj = PatchJob {
                key: key.into(),
                file: c.label.clone(),
                discs: c.discs.clone(),
                remove_base: false,
            };
            let stem = match (choices.len(), c.discs.len()) {
                (1, _) => p.output_stem(),
                (_, 1) => p.output_stem_for(Some(&c.label)),
                _ => p.output_stem_tagged(&c.label),
            };
            let t = std::time::Instant::now();
            let apply = if is_disc {
                apply_disc_patch
            } else {
                apply_cart_patch
            };
            let result = apply(
                system,
                p,
                &pj,
                &archive,
                &patches::Unpacker::new(&paths),
                &roms,
                &paths.tmp.join("patches"),
                &roms.join(".kiln-2"),
                &paths.states,
                &stem,
                false,
                &patch_io::Control::default(),
            );
            match result {
                Ok((dest, verified)) => {
                    installed += 1;
                    eprintln!("  {} ({verified:?}) in {:?}", dest.display(), t.elapsed());
                }
                Err(e) => eprintln!("  {}: {e:#}", c.label),
            }
        }
        assert!(installed > 0, "{key}: no choice installed");
    }
}

#[test]
fn disc_patch_jobs_round_trip() {
    let job = Job {
        id: 2,
        folder: "Roms/PS".into(),
        source: "rhdn".into(),
        name: "G (USA) [H]".into(),
        patch: Some(PatchJob {
            key: "h1".into(),
            file: "H".into(),
            discs: vec![crate::finder::model::jobs::DiscFile {
                file: "H D1.ppf".into(),
                disc: "G (USA) (Disc 1)".into(),
            }],
            remove_base: true,
        }),
        ..Job::default()
    };
    let json = serde_json::to_string(&[&job]).unwrap();
    let back: Vec<Job> = serde_json::from_str(&json).unwrap();
    assert_eq!(back[0], job);
}
