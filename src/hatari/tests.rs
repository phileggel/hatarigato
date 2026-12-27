
use super::*;

/// For a test that opens a window, for as long as it lasts: another window that opens over it
/// takes the pointer from it, and Hatari has the machine's mouse move.
static DISPLAY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn started() -> Hatari {
    let settings = Settings {
        tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
        floppy: None,
        hard_drive: None,
        program: None,
        machine: Machine::St,
        memory_kib: 1024,
        window: false,
    };
    let hatari = Hatari::start(&settings).await.unwrap();
    // EmuTOS has started its 200 Hz counter.
    sleep(Duration::from_secs(2)).await;
    hatari
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn the_200_hz_counter_stands_still_while_frozen() {
    let mut hatari = started().await;
    let mut seen = Vec::new();
    for _ in 0..2 {
        hatari.freeze().await.unwrap();
        for _ in 0..2 {
            let told = hatari.ask("m $4ba 4").await.unwrap();
            let line = told.lines().find(|line| line.starts_with("000004BA:"));
            seen.push(line.unwrap().to_owned());
            sleep(Duration::from_secs(1)).await;
        }
        hatari.resume().await.unwrap();
        sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(seen[0], seen[1]);
    assert_ne!(seen[1], seen[2]);
    assert_eq!(seen[2], seen[3]);
}

/// Put a program at $70000 and let it run.
async fn run(hatari: &mut Hatari, program: &str) -> Result<(), String> {
    hatari.freeze().await.unwrap();
    for command in [&format!("w $70000 {program}"), "r pc=$70000", "r sr=$2700"] {
        hatari.ask(command).await.unwrap();
    }
    hatari.resume().await
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_processor_that_waits_for_ever_can_be_frozen() {
    let mut hatari = started().await;
    run(&mut hatari, "$4e $72 $27 $00").await.unwrap(); // stop #$2700
    sleep(Duration::from_millis(500)).await;
    hatari.freeze().await.unwrap();
    assert_eq!(hatari.registers().await.unwrap().pc, "0x00070000");
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_processor_that_halts_is_told_with_the_reason() {
    let mut hatari = started().await;
    // movea.l #1,a7; move.w d0,-(a7): a fault, and no stack to tell it on.
    let why = run(&mut hatari, "$2e $7c 0 0 0 1 $3f 0").await.unwrap_err();
    assert!(why.starts_with("Hatari does not answer"), "{why}");
    assert!(why.contains("Halt dialog"), "{why}");
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_run_leaves_no_breakpoint_however_it_ends() {
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    assert!(hatari.run_until("pc > 0", 5).await.unwrap());
    assert!(!hatari.run_until("pc = 1", 5).await.unwrap());
    hatari.run_until("nonsense = 1", 5).await.unwrap_err();
    let none = "No conditional CPU breakpoints";
    assert!(hatari.ask("b").await.unwrap().contains(none));

    // Dropped on its way, as a cancelled call is.
    let run = hatari.run_until("pc = 1", 60000);
    timeout(Duration::from_millis(300), run).await.unwrap_err();
    assert!(!hatari.frozen);
    hatari.halt().await.unwrap();
    assert!(hatari.ask("b").await.unwrap().contains(none));
    hatari.registers().await.unwrap();
    hatari.resume().await.unwrap();
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_run_that_ends_as_it_is_cancelled_leaves_nothing_behind() {
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    let run = hatari.run_until("pc = 1", 100);
    timeout(Duration::from_millis(20), run).await.unwrap_err();
    // The limit is reached, and what Hatari wrote of it is not read yet.
    std::thread::sleep(Duration::from_millis(500));
    hatari.halt().await.unwrap();
    hatari.resume().await.unwrap();
    sleep(Duration::from_millis(500)).await;
    // It still runs: its fifo is read.
    let (marker, from) = (hatari.marker(), hatari.output.end());
    hatari.send(&format!("hatari-debug e {marker}")).unwrap();
    assert!(hatari.answer(from, marker).await.is_ok());
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_run_at_full_speed_is_the_same_and_never_sleeps() {
    async fn frame(hatari: &mut Hatari) -> u64 {
        decimal(&hatari.tell("hatari-debug e VBL").await.unwrap()).unwrap()
    }
    /// How long Hatari has used a processor or waited for one, and so did not sleep: at its
    /// own speed it sleeps through most of a frame, and never at full speed, however busy
    /// the computer is.
    fn awake(hatari: &Hatari) -> Duration {
        let told = format!("/proc/{}/schedstat", hatari.child.id().unwrap());
        let told = fs::read_to_string(told).unwrap();
        let spent = told.split_whitespace().take(2);
        Duration::from_nanos(spent.map(|one| one.parse::<u64>().unwrap()).sum())
    }
    async fn slowly(hatari: &mut Hatari, frames: u64) {
        let last = hatari.frame().await.unwrap() + frames - 1;
        hatari.ask("setopt --fast-forward no").await.unwrap();
        hatari.ask(&format!("b VBL > {last} :once")).await.unwrap();
        let from = hatari.output.end();
        assert!(hatari.write("c").await);
        assert!(hatari.written(from, &[MATCHED]).await.is_ok());
        // Its debugger goes on writing as it opens: all of it is before this answer.
        let (marker, from) = (hatari.marker(), hatari.output.end());
        assert!(hatari.write(&format!("e {marker}")).await);
        assert!(hatari.answer(from, marker).await.is_ok());
    }
    let mut hatari = started().await;
    // Each frame shows another colour.
    let program = "$21 $fc $00 $07 $00 $30 $00 $70 $46 $fc $23 $00 $60 $fe";
    hatari.freeze().await.unwrap();
    hatari
        .ask("w $70030 $52 $40 $31 $c0 $82 $40 $4e $73")
        .await
        .unwrap();
    hatari.resume().await.unwrap();
    run(&mut hatari, program).await.unwrap();
    hatari.freeze().await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    let state = folder.path().join("a.sav");
    hatari.save_state(&state).await.unwrap();
    let mut seen = Vec::new();
    for at_its_own in [true, false] {
        hatari.load_state(&state).await.unwrap();
        let begun = std::time::Instant::now();
        let before = awake(&hatari);
        if at_its_own {
            // By parts: a busy computer can take longer than an answer may.
            for _ in 0..5 {
                slowly(&mut hatari, 100).await;
            }
        } else {
            hatari.run_until("pc = 1", 500).await.unwrap();
        }
        let (took, awake) = (begun.elapsed(), awake(&hatari) - before);
        if !at_its_own {
            assert!(awake * 2 > took, "awake for {awake:?} of {took:?}");
        }
        let mut pictures = Vec::new();
        if at_its_own {
            slowly(&mut hatari, 1).await;
            for _ in 0..20 {
                let base = hatari.base().await.unwrap();
                slowly(&mut hatari, 1).await;
                pictures.push(hatari.shown(base).await.unwrap());
            }
        } else {
            let kept = hatari.capture_frames(20).await.unwrap();
            pictures.extend(kept.into_iter().map(|one| one.png));
        }
        assert_eq!(pictures.len(), 20);
        let ram = hatari.read_memory(0, 1 << 20).await.unwrap();
        let registers = serde_json::to_string(&hatari.registers().await.unwrap()).unwrap();
        seen.push((pictures, ram, registers));
    }
    assert!(seen[0].0 == seen[1].0, "the pictures differ");
    assert!(seen[0].1 == seen[1].1, "the memory differs");
    assert_eq!(seen[0].2, seen[1].2);

    // Resumed, it is at its own speed again, until it is told otherwise.
    hatari.resume().await.unwrap();
    for fast in [false, true, false] {
        hatari.fast_forward(fast).await.unwrap();
        let (begun, before) = (std::time::Instant::now(), awake(&hatari));
        let first = frame(&mut hatari).await;
        sleep(Duration::from_secs(1)).await;
        let made = frame(&mut hatari).await - first;
        let (took, awake) = (begun.elapsed(), awake(&hatari) - before);
        assert!(made > 0, "{fast}: no frame in {took:?}");
        if fast {
            assert!(awake * 2 > took, "awake for {awake:?} of {took:?}");
        } else {
            // 60 in a second, or fewer on a busy computer.
            let most = took.as_secs_f64() * 70.0;
            assert!((made as f64) < most, "{made} frames in {took:?}");
        }
    }
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_machine_reset_during_a_run_is_told() {
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    let fifo = hatari.fifo.clone();
    let reset = tokio::spawn(async move {
        sleep(Duration::from_millis(500)).await;
        fs::write(fifo, "hatari-shortcut warmreset\n").unwrap();
    });
    let why = hatari.run_until("pc = 1", 5000).await.unwrap_err();
    assert!(why.starts_with("the machine was reset"), "{why}");
    reset.await.unwrap();
    hatari.registers().await.unwrap();
}

/// The registers, one `address value` a line.
async fn hardware(hatari: &mut Hatari) -> Vec<String> {
    let read = hatari.hardware().await.unwrap().registers;
    read.iter()
        .map(|r| format!("{} {}", &r.address[4..], r.value))
        .collect()
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn the_hardware_is_what_the_machine_set_and_not_what_it_read_last() {
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    let before = hardware(&mut hatari).await;
    assert_eq!(hardware(&mut hatari).await, before);
    let video = hatari.ask("info video").await.unwrap();
    let base = u32::from_str_radix(
        video
            .split("Video base   : 0x")
            .nth(1)
            .unwrap()
            .split('\n')
            .next()
            .unwrap(),
        16,
    )
    .unwrap();
    for (address, value) in [("ff8201", base >> 16), ("ff8203", base >> 8 & 0xff)] {
        assert!(
            before.contains(&format!("{address} 0x{value:02x}")),
            "{before:?}"
        );
    }
    // EmuTOS runs its 200 Hz timer: 2457600 / 64 / 192.
    for line in ["fffa1d 0x51", "fffa23 0xc0"] {
        assert!(before.contains(&line.into()), "{before:?}");
    }

    // The machine sets registers, then reads each one back, and loops. What it read is
    // at $71000 on.
    let set: [(u32, u32); 11] = [
        (0xffff8201, 0x07),
        (0xffff8203, 0x80),
        (0xffff820a, 0x02),
        (0xffff8260, 0x01),
        (0xfffffa07, 0x20),
        (0xfffffa13, 0x20),
        (0xfffffa1f, 0x7b),
        (0xfffffa19, 0x07),
        (0xfffffa17, 0x47),
        (0xfffffa1d, 0xff),
        (0xfffffa15, 0x00),
    ];
    let mut program: Vec<u8> = Vec::new();
    let mut line = |words: &[u32]| {
        for word in words {
            program.extend((*word as u16).to_be_bytes());
        }
    };
    // move.w #$0635,$ffff8242.l; then move.w $ffff8242.l,$71100.l
    line(&[0x33fc, 0x0635, 0xffff, 0x8242]);
    line(&[0x33f9, 0xffff, 0x8242, 0x0007, 0x1100]);
    // move.b #value,address.l
    for (address, value) in set {
        line(&[0x13fc, value, address >> 16, address]);
    }
    // move.b address.l,$71000+n.l, a while later for the timer to have counted.
    line(&[0x303c, 0x7fff, 0x51c8, 0xfffe]);
    for (n, (address, _)) in set.iter().enumerate() {
        line(&[0x13f9, address >> 16, *address, 0x0007, 0x1000 + n as u32]);
    }
    line(&[0x60fe]);
    hatari.write_memory(0x70000, &program).await.unwrap();
    for command in ["r pc=$70000", "r sr=$2700"] {
        hatari.ask(command).await.unwrap();
    }
    let end = 0x70000 + program.len() - 2;
    assert!(
        hatari
            .run_until(&format!("pc = ${end:x}"), 50)
            .await
            .unwrap()
    );

    let after = hardware(&mut hatari).await;
    let told = |address: u32| {
        let start = format!("{:06x} 0x", address & 0xff_ffff);
        let line = after.iter().find_map(|line| line.strip_prefix(&start));
        u32::from_str_radix(line.unwrap(), 16).unwrap()
    };
    let read = hatari.read_memory(0x71000, set.len()).await.unwrap();
    for ((address, value), read) in set.into_iter().zip(read) {
        // The vector has five bits, and timers C and D three each.
        let has = match address {
            0xfffffa17 => 0xf8,
            0xfffffa1d => 0x77,
            _ => 0xff,
        };
        assert_eq!(told(address), value & has, "{address:x}");
        // The timer counts; the synchronisation and the resolution have two bits.
        match address {
            0xfffffa1f => assert_ne!(u32::from(read), value),
            0xffff820a | 0xffff8260 => assert_eq!(u32::from(read) & 3, value),
            _ => assert_eq!(u32::from(read) & has, value & has, "{address:x}"),
        }
    }
    assert_eq!(told(0xffff8242), 0x635);
    // A timer A that ran out, held off by the processor, is pending.
    assert!(hatari.run_until("pc = 1", 50).await.is_ok_and(|met| !met));
    let after = hardware(&mut hatari).await;
    assert!(after.contains(&"fffa0b 0x20".into()), "{after:?}");
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn the_screen_is_the_one_the_program_set() {
    let folder = tempfile::tempdir().unwrap();
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    // The first sixteen pixels are the sixteen colours in order, and the last one is 15.
    let mut frame = vec![0; screen::FRAME];
    frame[..8].copy_from_slice(&[0x55, 0x55, 0x33, 0x33, 0x0f, 0x0f, 0x00, 0xff]);
    for plane in 0..4 {
        frame[screen::FRAME - 1 - 2 * plane] = 1;
    }
    hatari.write_memory(0x60000, &frame).await.unwrap();
    // move.b #6,$8201.w; move.b #0,$8203.w; move.w #$0123,$8240.w; move.w #$0765,$825e.w
    // move.b #mode,$8260.w; bra.s *
    let program = |mode| {
        format!(
            "$11 $fc $00 $06 $82 $01 $11 $fc $00 $00 $82 $03 $31 $fc $01 $23 $82 $40 \
                 $31 $fc $07 $65 $82 $5e $11 $fc $00 ${mode} $82 $60 $60 $fe"
        )
    };
    hatari.resume().await.unwrap();
    run(&mut hatari, &program(0)).await.unwrap();
    sleep(Duration::from_millis(100)).await;
    hatari.freeze().await.unwrap();
    let png = hatari.capture(&folder.path().join("a.png")).await.unwrap();
    assert_eq!(fs::read(folder.path().join("a.png")).unwrap(), png);
    let again = hatari.capture(&folder.path().join("b.png")).await.unwrap();
    assert_eq!(png, again);
    // After the header, the palette: the first colour and the last.
    assert_eq!(png[41..44], [36, 72, 109]);
    assert_eq!(png[86..89], [255, 218, 182]);
    let mut lines = Vec::new();
    let packed = &png[101..];
    io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(packed), &mut lines).unwrap();
    assert_eq!(lines.len(), 200 * 161);
    assert_eq!(
        lines[..9],
        [0, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]
    );
    assert!(lines[9..200 * 161 - 1].iter().all(|b| *b == 0));
    assert_eq!(lines[200 * 161 - 1], 0x0f);

    hatari.resume().await.unwrap();
    for (mode, name) in [(1, "medium"), (2, "high")] {
        run(&mut hatari, &program(mode)).await.unwrap();
        sleep(Duration::from_millis(100)).await;
        hatari.freeze().await.unwrap();
        let refused = hatari
            .capture(&folder.path().join("c.png"))
            .await
            .unwrap_err();
        assert!(refused.contains(name), "{refused}");
        hatari.resume().await.unwrap();
    }
    assert!(!folder.path().join("c.png").exists());
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn the_machine_reads_the_floppy_that_was_inserted() {
    let folder = tempfile::tempdir().unwrap();
    let image = |name: &str, held: &[u8]| {
        let file = folder.path().join(name);
        fs::write(&file, held).unwrap();
        file
    };
    // The boot sector tells one from the other: the rest of it is a sound one.
    let floppy = |mark: u8| {
        let mut held = vec![0; 720 * 1024];
        held[11..30].copy_from_slice(&[
            0, 2, 2, 1, 0, 2, 112, 0, 0xa0, 5, 0xf9, 5, 0, 9, 0, 2, 0, 0, 0,
        ]);
        held[64] = mark;
        held
    };
    let first = image("first.st", &floppy(0x11));
    let second = image(&format!("the {}.ST", "second".repeat(40)), &floppy(0x22));
    let settings = Settings {
        tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
        floppy: Some(first.clone()),
        hard_drive: None,
        program: None,
        machine: Machine::St,
        memory_kib: 1024,
        window: false,
    };
    let mut hatari = Hatari::start(&settings).await.unwrap();
    sleep(Duration::from_secs(4)).await;
    // XBIOS Floprd: one sector, the first, to $60000; then for ever.
    let program = "w $70000 $3f $3c $00 $01 $42 $67 $42 $67 $3f $3c $00 $01 $42 $67 $42 $a7 \
                       $48 $79 $00 $06 $00 $00 $3f $3c $00 $08 $4e $4e $4f $ef $00 $14 $60 $fe";
    for (inserted, mark) in [(None, 0x11), (Some(&second), 0x22), (Some(&first), 0x11)] {
        for frozen in [false, true] {
            if frozen {
                hatari.freeze().await.unwrap();
            }
            if let Some(file) = inserted {
                let tried = hatari.tried(file).await.unwrap();
                hatari.insert_floppy(&tried).await.unwrap();
            }
            assert_eq!(hatari.frozen, frozen);
            if !frozen {
                hatari.freeze().await.unwrap();
            }
            for command in ["w $60040 $00", program, "r pc=$70000", "r sr=$2300"] {
                hatari.ask(command).await.unwrap();
            }
            assert!(hatari.run_until("pc = $70020", 500).await.unwrap());
            assert_eq!(hatari.read_memory(0x60040, 1).await.unwrap(), [mark]);
            hatari.resume().await.unwrap();
        }
    }
    assert_eq!(fs::read(&second).unwrap(), floppy(0x22));
    // Hatari would eject the one that is there, or fall once the machine turns the disk.
    hatari.freeze().await.unwrap();
    for bad in [
        image("tiny.st", &[0; 5120]),
        image("bad.msa", b"none"),
        image("bad.bin", &floppy(0x33)),
    ] {
        let refused = hatari.tried(&bad).await.unwrap_err();
        assert!(
            refused.contains("Hatari does not take this floppy image"),
            "{refused}"
        );
        assert!(!hatari.ended());
    }
    for command in ["w $60040 $00", "r pc=$70000", "r sr=$2300"] {
        hatari.ask(command).await.unwrap();
    }
    assert!(hatari.run_until("pc = $70020", 500).await.unwrap());
    assert_eq!(hatari.read_memory(0x60040, 1).await.unwrap(), [0x11]);
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn the_machine_receives_the_key_and_its_release() {
    let mut hatari = started().await;
    // For ever: once a byte is in from the keyboard ($fffc00, bit 0), keep it at $60000 on.
    let program = "$41 $f9 $00 $06 $00 $00 $08 $38 $00 $00 $fc $00 $67 $f8 \
                       $10 $f8 $fc $02 $60 $f2";
    for fast in [false, true] {
        hatari.fast_forward(fast).await.unwrap();
        hatari.freeze().await.unwrap();
        hatari.write_memory(0x60000, &[0xee; 8]).await.unwrap();
        hatari.resume().await.unwrap();
        run(&mut hatari, program).await.unwrap();
        sleep(Duration::from_millis(200)).await;
        hatari.press_key(0x05, 5).await.unwrap();
        hatari.freeze().await.unwrap();
        let held = hatari.read_memory(0x60000, 3).await.unwrap();
        assert_eq!(held, [0x05, 0x85, 0xee]);
        hatari.resume().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_frozen_machine_has_the_key_at_the_frame_it_is_given_for() {
    let mut hatari = started().await;
    // At 50 Hz, whatever the ROM image is for: move.b #2,$ffff820a; bra *
    run(&mut hatari, "$11 $fc $00 $02 $82 $0a $60 $fe")
        .await
        .unwrap();
    hatari.freeze().await.unwrap();
    // To the start of a frame, and of the first whole one at that rate.
    hatari.run_until(NEVER, 3).await.unwrap();
    for frames in [1, 2, 7, 1, 1, 1, 1, 1, 1, 1, 1, 1] {
        hatari.trace(Some(MOUSE)).await.unwrap();
        let (now, from) = (hatari.frame().await.unwrap(), hatari.output.end());
        hatari.press_key(0x39, frames).await.unwrap();
        assert!(hatari.frozen);
        let frames = u64::from(frames);
        assert_eq!(hatari.frame().await.unwrap(), now + frames + 1);
        // The byte of the release can be still to go.
        hatari.run_until(NEVER, 1).await.unwrap();
        let told = hatari.output.since(from);
        let at = |byte: &str| -> u64 {
            let line = told.lines().find(|line| line.contains(byte)).unwrap();
            let frame = line.split("VBL=").nth(1).unwrap();
            frame.split(' ').next().unwrap().parse().unwrap()
        };
        assert_eq!(at("tsr=0x39") - now, 0);
        assert_eq!(at("tsr=0xb9") - now, frames);
    }
    // At 60 Hz, one frame in nine has no time at which Hatari reads: it is the next one.
    hatari.resume().await.unwrap();
    run(&mut hatari, "$11 $fc $00 $00 $82 $0a $60 $fe")
        .await
        .unwrap();
    hatari.freeze().await.unwrap();
    hatari.run_until(NEVER, 3).await.unwrap();
    let mut made = Vec::new();
    for _ in 0..18 {
        let now = hatari.frame().await.unwrap();
        hatari.give("hatari-debug e 0").await.unwrap();
        made.push(hatari.frame().await.unwrap() - now);
    }
    assert_eq!(
        made.iter().filter(|made| **made == 2).count(),
        2,
        "{made:?}"
    );
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS and a display"]
async fn a_program_that_reads_the_mouse_itself_follows_it() {
    let _alone = DISPLAY.lock().await;
    let settings = Settings {
        tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
        floppy: None,
        hard_drive: None,
        program: None,
        machine: Machine::St,
        memory_kib: 1024,
        window: true,
    };
    let mut hatari = Hatari::start(&settings).await.unwrap();
    sleep(Duration::from_secs(2)).await;
    // For ever: wait for the head of a packet, and add the two bytes that follow to the words
    // at $60000 and $60002.
    let program = "$61 $20 $02 $00 $00 $fc $0c $00 $00 $f8 $66 $f4 \
                       $61 $14 $48 $80 $d1 $79 $00 $06 $00 $00 \
                       $61 $0a $48 $80 $d1 $79 $00 $06 $00 $02 $60 $de \
                       $08 $38 $00 $00 $fc $00 $67 $f8 $10 $38 $fc $02 $4e $75";
    hatari.freeze().await.unwrap();
    hatari
        .write_memory(0x60000, &[0, 160, 0, 100])
        .await
        .unwrap();
    hatari.resume().await.unwrap();
    run(&mut hatari, program).await.unwrap();
    let kept = [0x60000, 0x60002];
    for to in [(0, 0), (319, 199), (1, 198), (160, 100), (161, 100)] {
        hatari.point_mouse(to, kept).await.unwrap();
        assert_eq!(hatari.look(Some(kept)).await.unwrap().2, to);
    }
    // Three widths of the screen, which no window holds, and quickly.
    let from = std::time::Instant::now();
    hatari.move_mouse(-960, 300).await.unwrap();
    assert!(from.elapsed() < Duration::from_millis(1200));
    assert_eq!(hatari.look(Some(kept)).await.unwrap().2, (161 - 960, 400));
    hatari.move_mouse(960, -300).await.unwrap();

    // In medium resolution, two pixels across are one across the screen of the window.
    run(&mut hatari, &format!("$11 $fc $00 $01 $82 $60 {program}"))
        .await
        .unwrap();
    for to in [(639, 199), (161, 100)] {
        hatari.point_mouse(to, kept).await.unwrap();
        assert_eq!(hatari.look(Some(kept)).await.unwrap().2, to);
    }
    run(&mut hatari, &format!("$11 $fc $00 $00 $82 $60 {program}"))
        .await
        .unwrap();

    // A drag: each button is told, and held while the pointer moves.
    for button in [LEFT, RIGHT] {
        hatari.press_button(button, true).await.unwrap();
        let again = hatari.press_button(button, true).await.unwrap_err();
        assert_eq!(again, "the button is already down");
        let mut told = Vec::new();
        let from = hatari.output.end();
        hatari.point_mouse((100, 50), kept).await.unwrap();
        hatari.told_by_mouse(from, &mut told);
        assert!(packets(&told).count() >= 1);
        assert!(packets(&told).all(|(buttons, ..)| buttons == button));
        hatari.press_button(button, false).await.unwrap();
        hatari.point_mouse((161, 100), kept).await.unwrap();
    }
    let from = hatari.output.end();
    hatari.click(LEFT).await.unwrap();
    let mut told = Vec::new();
    hatari.told_by_mouse(from, &mut told);
    let buttons: Vec<u8> = packets(&told).map(|(buttons, ..)| buttons).collect();
    assert_eq!(buttons, [2, 0]);
    hatari.fast_forward(true).await.unwrap();
    for to in [(10, 20), (161, 100)] {
        hatari.point_mouse(to, kept).await.unwrap();
        let from = hatari.output.end();
        hatari.click(LEFT).await.unwrap();
        // No longer than at its own speed.
        let told = hatari.output.since(from);
        let frame = |head: &str| -> u64 {
            let line = told.lines().find(|line| line.contains(head)).unwrap();
            let frame = line.split("VBL=").nth(1).unwrap();
            frame.split(' ').next().unwrap().parse().unwrap()
        };
        let held = frame("tx tsr=0xf8") - frame("tx tsr=0xfa");
        assert!((5..=15).contains(&held), "held for {held} frames");
    }
    hatari.fast_forward(false).await.unwrap();
    let refused = hatari.point_mouse((320, 0), kept).await.unwrap_err();
    assert!(refused.contains("320, 0 is not on the screen"), "{refused}");
    // A program that does nothing of it.
    run(&mut hatari, "$60 $fe").await.unwrap();
    let refused = hatari.point_mouse((5, 5), kept).await.unwrap_err();
    assert_eq!(refused, "the pointer is at 161, 100, and not at 5, 5");
    // One that has the mouse told in another way: $12 to the keyboard chip disables it.
    run(&mut hatari, "$11 $fc $00 $12 $fc $02 $60 $fe")
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    let refused = hatari.move_mouse(5, 5).await.unwrap_err();
    assert!(
        refused.starts_with("the machine was told of a move of 0, 0"),
        "{refused}"
    );
    assert!(!hatari.frozen);
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS and a display"]
async fn a_loaded_state_has_the_buttons_that_were_down_in_it() {
    let _alone = DISPLAY.lock().await;
    let settings = Settings {
        tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
        floppy: None,
        hard_drive: None,
        program: None,
        machine: Machine::St,
        memory_kib: 1024,
        window: true,
    };
    let folder = tempfile::tempdir().unwrap();
    let (up, down) = (folder.path().join("up"), folder.path().join("down"));
    let mut hatari = Hatari::start(&settings).await.unwrap();
    sleep(Duration::from_secs(4)).await;
    hatari.freeze().await.unwrap();
    hatari.save_state(&up).await.unwrap();
    hatari.press_button(LEFT, true).await.unwrap();
    hatari.save_state(&down).await.unwrap();
    // From one with the button up, it is pressed each time, and told each time.
    for _ in 0..2 {
        hatari.load_state(&up).await.unwrap();
        hatari.press_button(LEFT, true).await.unwrap();
    }
    hatari.load_state(&up).await.unwrap();
    // From one with the button down, the drag goes on, in another session too.
    let mut other = Hatari::start(&settings).await.unwrap();
    other.freeze().await.unwrap();
    for hatari in [&mut hatari, &mut other] {
        hatari.load_state(&down).await.unwrap();
        let again = hatari.press_button(LEFT, true).await.unwrap_err();
        assert_eq!(again, "the button is already down");
        let from = hatari.output.end();
        hatari.move_mouse(10, 5).await.unwrap();
        let mut told = Vec::new();
        hatari.told_by_mouse(from, &mut told);
        assert!(packets(&told).count() >= 1);
        assert!(packets(&told).all(|(buttons, ..)| buttons == LEFT));
        hatari.press_button(LEFT, false).await.unwrap();
    }
    // A move that the machine cuts short leaves no trace on.
    let _ = hatari.send("hatari-shortcut coldreset");
    let refused = hatari.move_mouse(10, 5).await.unwrap_err();
    assert!(refused.starts_with("the machine was reset"), "{refused}");
    let from = hatari.output.end();
    hatari.run_until(NEVER, 100).await.unwrap();
    let told = hatari.output.since(from);
    assert!(!told.contains("ikbd acia"), "{told}");
}

#[tokio::test]
async fn a_display_that_does_not_answer_holds_up_nothing_else() {
    let (mouse, display) = crate::mouse::tests::faked();
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        drop(display);
    });
    let mouse = Arc::new(mouse);
    let begun = std::time::Instant::now();
    let sent = timeout(Duration::from_millis(100), push_button(&mouse, LEFT, true));
    assert!(sent.await.is_err());
    assert!(begun.elapsed() < Duration::from_secs(1));
    late.join().unwrap();
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS and a display"]
async fn no_button_is_left_down() {
    let _alone = DISPLAY.lock().await;
    let settings = Settings {
        tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
        floppy: None,
        hard_drive: None,
        program: None,
        machine: Machine::St,
        memory_kib: 1024,
        window: true,
    };
    let mut hatari = Hatari::start(&settings).await.unwrap();
    sleep(Duration::from_secs(2)).await;
    async fn all_up(hatari: &mut Hatari, what: &str) {
        let from = hatari.output.end();
        hatari.move_mouse(5, 5).await.unwrap();
        let mut told = Vec::new();
        hatari.told_by_mouse(from, &mut told);
        let up = packets(&told).all(|(buttons, ..)| buttons == 0);
        assert!(up, "after {what}: {told:02x?}");
    }
    // For ever: keep each byte of the keyboard chip at $60006.
    let program = "$08 $38 $00 $00 $fc $00 $67 $f8 $13 $f8 $fc $02 $00 $06 $00 $06 $60 $ee";
    // The keyboard chip is told to say nothing of the mouse, and then to do so again.
    run(&mut hatari, &format!("$11 $fc $00 $12 $fc $02 {program}"))
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    for refused in [
        hatari.click(LEFT).await,
        hatari.press_button(LEFT, true).await,
    ] {
        assert!(
            refused
                .unwrap_err()
                .starts_with("the machine was told nothing")
        );
    }
    assert!(hatari.press_button(LEFT, false).await.is_err());
    run(&mut hatari, &format!("$11 $fc $00 $08 $fc $02 {program}"))
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    all_up(&mut hatari, "a refused press").await;

    // Both are released, though the machine is told of neither.
    for button in [LEFT, RIGHT] {
        hatari.press_button(button, true).await.unwrap();
    }
    run(&mut hatari, &format!("$11 $fc $00 $12 $fc $02 {program}"))
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    let refused = hatari.release(0).await.unwrap_err();
    assert!(refused.starts_with("the machine was told nothing"));
    assert_eq!(hatari.held, 0);
    run(&mut hatari, &format!("$11 $fc $00 $08 $fc $02 {program}"))
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    all_up(&mut hatari, "a refused release").await;

    // The debugger opens as the press is told: what a hand does from the window.
    let _ = hatari.send("hatari-debug b ( $60006 ).b = $fa :once");
    sleep(Duration::from_millis(200)).await;
    let refused = hatari.click(LEFT).await.unwrap_err();
    assert!(
        refused.starts_with("the debugger was opened by hand"),
        "{refused}"
    );
    assert!(hatari.frozen);
    hatari.resume().await.unwrap();
    all_up(&mut hatari, "a press seen by hand").await;

    // The display took the press, for all that is known, and is gone before it said so.
    let (mouse, display) = crate::mouse::tests::faked();
    drop(display);
    let refused = hatari.push(&Arc::new(mouse), LEFT, true).await.unwrap_err();
    assert!(refused.starts_with("Hatari's window cannot"), "{refused}");
    assert_eq!(hatari.held, LEFT);
    hatari.press_button(LEFT, false).await.unwrap_err();
    assert_eq!(hatari.held, 0);
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn each_picture_is_kept_once_with_the_frames_it_lasts() {
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    // Show $60000, have each frame call $70030, and wait for ever.
    let program = "$11 $fc $00 $06 $82 $01 $11 $fc $00 $00 $82 $03 \
                       $21 $fc $00 $07 $00 $30 $00 $70 $41 $f9 $00 $07 $00 $40 \
                       $46 $fc $23 $00 $60 $fe";
    // Each frame takes a colour and sixteen pixels from the list at $70040, and reads the
    // colour: Hatari then gives its unused bits any value.
    let each = "$31 $d8 $82 $40 $33 $d8 $00 $06 $00 $00 $4a $78 $82 $40 $4e $73";
    hatari
        .write_memory(0x60000, &[0; screen::FRAME])
        .await
        .unwrap();
    let list = [[0, 0]; 3]
        .into_iter()
        .chain([[7, 0]; 2])
        .chain([[7, 0xff]; 4])
        .chain([[0, 0]; 9]);
    let list: Vec<u8> = list
        .flat_map(|[colour, pixels]| [0, colour, pixels, pixels])
        .collect();
    hatari.write_memory(0x70040, &list).await.unwrap();
    for command in [
        &format!("w $70000 {program}"),
        &format!("w $70030 {each}"),
        "r pc=$70000",
        "r sr=$2700",
    ] {
        hatari.ask(command).await.unwrap();
    }
    let from = std::time::Instant::now();
    let pictures = hatari.capture_frames(12).await.unwrap();
    println!("12 frames took {:?}", from.elapsed());
    let lasted: Vec<_> = pictures.iter().map(|one| (one.first, one.frames)).collect();
    assert_eq!(lasted, [(1, 3), (4, 2), (6, 4), (10, 3)]);
    let palette = hatari.read_memory(PALETTE, 32).await.unwrap();
    for (picture, colour, pixels) in [(0, 0, 0), (1, 7, 0), (2, 7, 0xff), (3, 0, 0)] {
        let mut frame = vec![0; screen::FRAME];
        frame[..2].fill(pixels);
        let mut palette = palette.clone();
        palette[1] = colour;
        assert!(
            pictures[picture].png == screen::png(&frame, &palette),
            "{picture}"
        );
    }
    assert!(hatari.frozen);
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn a_picture_has_the_colours_it_was_shown_with() {
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    let program = "$70 $00 $43 $f9 $00 $07 $01 $00 $41 $f9 $00 $07 $00 $60 \
                       $11 $fc $00 $05 $82 $01 $11 $fc $00 $00 $82 $03 \
                       $21 $fc $00 $07 $00 $40 $00 $70 $46 $fc $23 $00 $60 $fe";
    // As each frame starts: note at $70100 where the video chip reads, then take the next
    // screen and a colour from the list at $70060.
    let each = "$12 $f8 $82 $05 $11 $d8 $82 $01 $10 $18 $31 $c0 $82 $40 $4e $73";
    let turns = [[6, 1], [5, 2], [6, 3], [5, 4], [6, 5], [5, 6]];
    hatari
        .write_memory(0x70060, turns.as_flattened())
        .await
        .unwrap();
    for screen in [5u8, 6] {
        let filled = [screen; screen::FRAME];
        hatari
            .write_memory(u32::from(screen) << 16, &filled)
            .await
            .unwrap();
    }
    for command in [
        &format!("w $70000 {program}"),
        &format!("w $70040 {each}"),
        "r pc=$70000",
        "r sr=$2700",
    ] {
        hatari.ask(command).await.unwrap();
    }
    let pictures = hatari.capture_frames(5).await.unwrap();
    let read = hatari.read_memory(0x70100, 5).await.unwrap();
    assert_eq!(read, [5, 6, 5, 6, 5]);
    let palette = hatari.read_memory(PALETTE, 32).await.unwrap();
    assert_eq!(pictures.len(), 5);
    for (n, picture) in pictures.iter().enumerate() {
        let mut palette = palette.clone();
        palette[..2].copy_from_slice(&[0, turns[n][1]]);
        assert!(
            picture.png == screen::png(&[read[n]; screen::FRAME], &palette),
            "{n}"
        );
    }

    // A machine reset during a run is frozen in frame 0, and goes on from there.
    let _ = hatari.send("hatari-shortcut coldreset");
    let refused = hatari.run_until("pc = 1", 50).await.unwrap_err();
    assert!(refused.starts_with("the machine was reset"), "{refused}");
    assert_eq!(hatari.frame().await.unwrap(), 0);
    hatari.capture_frames(3).await.unwrap();
}

#[tokio::test]
#[ignore = "needs a ROM image in $TOS"]
async fn the_writes_to_the_sound_chip_are_those_of_the_program() {
    let mut hatari = started().await;
    hatari.freeze().await.unwrap();
    // Take the frame's interrupt for $70030, and wait for ever.
    let program = "$41 $f9 $00 $07 $00 $80 $21 $fc $00 $07 $00 $30 $00 $70 \
                       $46 $fc $23 $00 $60 $fe";
    // Each frame: a note from the list at $70080 to register 0, twice, then $38 to register
    // 7 by one long.
    let each = "$11 $fc $00 $00 $88 $00 $11 $d0 $88 $02 $11 $d8 $88 $02 \
                    $21 $fc $07 $00 $38 $00 $88 $00 $4e $73";
    let notes = [0x1c, 0xfe, 0xef, 0xef, 0x0a, 0x00];
    hatari.write_memory(0x70080, &notes).await.unwrap();
    for command in [
        &format!("w $70000 {program}"),
        &format!("w $70030 {each}"),
        "r pc=$70000",
        "r sr=$2700",
    ] {
        hatari.ask(command).await.unwrap();
    }
    let state = hatari.folder.path().join("a.sav");
    hatari.save_state(&state).await.unwrap();
    let first = hatari.capture_sound(5).await.unwrap();
    // The frame that was under way, and so the first note, is before the first whole one.
    let start = notes
        .iter()
        .position(|note| first.starts_with(&format!("1 0 {note:#04x}\n")));
    let start = start.unwrap_or_else(|| panic!("{first}"));
    assert!(start <= 1, "{first}");
    let expected: String = (1..=5)
        .map(|frame| {
            let note = notes[start + frame - 1];
            format!("{frame} 0 {note:#04x}\n{frame} 0 {note:#04x}\n{frame} 7 0x38\n")
        })
        .collect();
    assert_eq!(first, expected);
    assert!(hatari.frozen);

    hatari.load_state(&state).await.unwrap();
    assert_eq!(hatari.capture_sound(5).await.unwrap(), first);
    // No trace is left on.
    let from = hatari.output.end();
    hatari.run_until("pc = 1", 3).await.unwrap();
    assert!(!hatari.output.since(from).contains("ym write"));

    // Each frame resets the chips.
    hatari.ask("w $70030 $4e $70 $4e $73").await.unwrap();
    let refused = hatari.capture_sound(2).await.unwrap_err();
    assert!(
        refused.contains("resets the sound chip in frame 1"),
        "{refused}"
    );
}
