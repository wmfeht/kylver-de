use kylver_protocol::shm_ring::{
    FrameCommitMeta, INSTANCE_BYTE_SIZE, PanelGlassSpec, RING_SLOTS, RingHeader, RingLayout,
    ShmRingReader, ShmRingWriter,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const MAX_INSTANCES: u32 = 8;
const ATLAS_W: u32 = 16;
const ATLAS_MAX_H: u32 = 16;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ShmAction {
    WriteInstances {
        slot: usize,
        count: u32,
        fill: u8,
    },
    WriteAtlasRows {
        slot: usize,
        y_start: u32,
        y_end: u32,
        fill: u8,
    },
    ValidateAndReadCommit {
        slot: u32,
        instance_count: u32,
        dirty_start: u32,
        dirty_end: u32,
        atlas_w: u32,
        atlas_h: u32,
    },
    ReopenReader,
}

pub struct ShmApp {
    pub writer: ShmRingWriter,
    pub reader: ShmRingReader,
    pub expected_instances: [Vec<u8>; RING_SLOTS],
    pub expected_atlas: [Vec<u8>; RING_SLOTS],
    pub check_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShmSnap {
    pub byte_size: usize,
    pub slot0_inst_len: usize,
    pub slot1_inst_len: usize,
}

pub struct ShmHost;

impl Host for ShmHost {
    type App = ShmApp;
    type Action = ShmAction;
    type Reply = ();
    type Snap = ShmSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<ShmApp, Failure> {
        let layout = RingLayout::new(MAX_INSTANCES, ATLAS_W, ATLAS_MAX_H)
            .map_err(|e| Failure::assert("layout-new", format!("RingLayout::new failed: {e}")))?;
        let writer = ShmRingWriter::create("kylver-tear-shm", layout)
            .map_err(|e| Failure::assert("writer-create", format!("create failed: {e}")))?;
        let fd = writer
            .try_clone_fd()
            .map_err(|e| Failure::assert("clone-fd", format!("clone_fd failed: {e}")))?;
        let reader = ShmRingReader::from_fd(fd, writer.byte_size())
            .map_err(|e| Failure::assert("reader-open", format!("from_fd failed: {e}")))?;
        let atlas_bytes = (ATLAS_W * ATLAS_MAX_H) as usize;
        Ok(ShmApp {
            writer,
            reader,
            expected_instances: [Vec::new(), Vec::new()],
            expected_atlas: [vec![0u8; atlas_bytes], vec![0u8; atlas_bytes]],
            check_err: None,
        })
    }

    fn act(&self, app: &mut ShmApp, action: ShmAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.check_err = None;
        match action {
            ShmAction::WriteInstances { slot, count, fill } => {
                let bytes = vec![fill; (count as usize) * INSTANCE_BYTE_SIZE];
                let res = app.writer.write_slot_instances(slot, &bytes);
                let should_ok = slot < RING_SLOTS && count <= MAX_INSTANCES;
                match (should_ok, res) {
                    (true, Ok(n)) => {
                        if n != count {
                            app.check_err = Some((
                                "write-instance-count".to_owned(),
                                format!("wrote {count} instances but returned {n}"),
                            ));
                        } else {
                            app.expected_instances[slot] = bytes;
                            let mut read_back = Vec::new();
                            if let Err(e) =
                                app.reader.read_slot_instances(slot, count, &mut read_back)
                            {
                                app.check_err = Some((
                                    "read-instances-after-write".to_owned(),
                                    format!("read failed: {e}"),
                                ));
                            } else if read_back != app.expected_instances[slot] {
                                app.check_err = Some((
                                    "instances-roundtrip".to_owned(),
                                    format!("slot {slot} read back mismatch"),
                                ));
                            }
                        }
                    }
                    (true, Err(e)) => {
                        app.check_err = Some((
                            "valid-write-instances-ok".to_owned(),
                            format!("valid write failed: {e}"),
                        ));
                    }
                    (false, Ok(n)) => {
                        app.check_err = Some((
                            "invalid-write-instances-rejected".to_owned(),
                            format!("invalid write slot={slot} count={count} succeeded with {n}"),
                        ));
                    }
                    (false, Err(_)) => {}
                }
            }
            ShmAction::WriteAtlasRows {
                slot,
                y_start,
                y_end,
                fill,
            } => {
                let row_count = y_end.saturating_sub(y_start) as usize;
                let data = vec![fill; row_count * (ATLAS_W as usize)];
                let res = app
                    .writer
                    .write_slot_atlas_rows(slot, y_start, y_end, &data);
                let should_ok = slot < RING_SLOTS && y_start <= y_end && y_end <= ATLAS_MAX_H;
                match (should_ok, res) {
                    (true, Ok(())) => {
                        let start = (y_start * ATLAS_W) as usize;
                        let end = (y_end * ATLAS_W) as usize;
                        app.expected_atlas[slot][start..end].copy_from_slice(&data);
                        let mut full = Vec::new();
                        if let Err(e) =
                            app.reader
                                .read_slot_atlas_rows(slot, 0, ATLAS_MAX_H, &mut full)
                        {
                            app.check_err = Some((
                                "read-atlas-after-write".to_owned(),
                                format!("read atlas failed: {e}"),
                            ));
                        } else if full != app.expected_atlas[slot] {
                            app.check_err = Some((
                                "atlas-no-clobber".to_owned(),
                                format!(
                                    "slot {slot} atlas bytes mismatch after writing {y_start}..{y_end}"
                                ),
                            ));
                        }
                    }
                    (true, Err(e)) => {
                        app.check_err = Some((
                            "valid-write-atlas-ok".to_owned(),
                            format!("valid atlas write failed: {e}"),
                        ));
                    }
                    (false, Ok(())) => {
                        app.check_err = Some((
                            "invalid-write-atlas-rejected".to_owned(),
                            format!("invalid atlas write slot={slot} {y_start}..{y_end} succeeded"),
                        ));
                    }
                    (false, Err(_)) => {}
                }
            }
            ShmAction::ValidateAndReadCommit {
                slot,
                instance_count,
                dirty_start,
                dirty_end,
                atlas_w,
                atlas_h,
            } => {
                let meta = FrameCommitMeta {
                    slot_idx: slot,
                    frame_seq: 1,
                    instance_count,
                    atlas_dirty_y_start: dirty_start,
                    atlas_dirty_y_end: dirty_end,
                    atlas_width: atlas_w,
                    atlas_height: atlas_h,
                    glass: PanelGlassSpec::default(),
                    wants_next_frame: false,
                };
                if app.reader.layout().validate_commit(&meta).is_ok() {
                    // If validate_commit accepts `meta`, reading those instances and dirty rows MUST succeed!
                    let mut inst = Vec::new();
                    if let Err(e) = app.reader.read_slot_instances(
                        meta.slot_idx as usize,
                        meta.instance_count,
                        &mut inst,
                    ) {
                        app.check_err = Some((
                            "validated-commit-instances-readable".to_owned(),
                            format!(
                                "validate_commit accepted {meta:?} but read_slot_instances failed: {e}"
                            ),
                        ));
                    }
                    let mut atlas = Vec::new();
                    if let Err(e) = app.reader.read_slot_atlas_rows(
                        meta.slot_idx as usize,
                        meta.atlas_dirty_y_start,
                        meta.atlas_dirty_y_end,
                        &mut atlas,
                    ) {
                        app.check_err = Some((
                            "validated-commit-atlas-readable".to_owned(),
                            format!(
                                "validate_commit accepted {meta:?} but read_slot_atlas_rows failed: {e}"
                            ),
                        ));
                    }
                }
            }
            ShmAction::ReopenReader => {
                let header_bytes = app.writer.layout().to_header().to_bytes();
                match RingHeader::from_bytes(&header_bytes)
                    .and_then(|h| RingLayout::from_header(&h))
                {
                    Ok(layout) if layout == *app.writer.layout() => {}
                    other => {
                        app.check_err = Some((
                            "header-roundtrip".to_owned(),
                            format!("header roundtrip failed: {other:?}"),
                        ));
                    }
                }
                let fd = app
                    .writer
                    .try_clone_fd()
                    .map_err(|e| Failure::assert("reclone-fd", format!("clone_fd failed: {e}")))?;
                match ShmRingReader::from_fd(fd, app.writer.byte_size()) {
                    Ok(r) => app.reader = r,
                    Err(e) => {
                        app.check_err = Some((
                            "reopen-reader".to_owned(),
                            format!("ShmRingReader::from_fd failed: {e}"),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &ShmApp, _ctx: &HostCtx) -> Option<ShmSnap> {
        Some(ShmSnap {
            byte_size: app.writer.byte_size(),
            slot0_inst_len: app.expected_instances[0].len(),
            slot1_inst_len: app.expected_instances[1].len(),
        })
    }
}

pub struct ShmRingTest;

impl Test for ShmRingTest {
    type State = ();
    type Action = ShmAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "shm-ring".to_owned(),
            description: Some(
                "Double-buffered memfd SHM ring isolation, bounds, and commit validation"
                    .to_owned(),
            ),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["shm".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("shm", ShmHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ShmAction>> {
        vec![
            Choice::exact(ShmAction::WriteInstances {
                slot: 0,
                count: 0,
                fill: 0xAA,
            }),
            Choice::exact(ShmAction::WriteInstances {
                slot: 0,
                count: 3,
                fill: 0x11,
            })
            .weight(2),
            Choice::exact(ShmAction::WriteInstances {
                slot: 1,
                count: 8,
                fill: 0x22,
            })
            .weight(2),
            Choice::exact(ShmAction::WriteInstances {
                slot: 0,
                count: 9,
                fill: 0x33,
            }),
            Choice::exact(ShmAction::WriteInstances {
                slot: 2,
                count: 1,
                fill: 0x44,
            }),
            Choice::exact(ShmAction::WriteAtlasRows {
                slot: 0,
                y_start: 0,
                y_end: 4,
                fill: 0x55,
            })
            .weight(2),
            Choice::exact(ShmAction::WriteAtlasRows {
                slot: 0,
                y_start: 4,
                y_end: 16,
                fill: 0x66,
            })
            .weight(2),
            Choice::exact(ShmAction::WriteAtlasRows {
                slot: 1,
                y_start: 2,
                y_end: 10,
                fill: 0x77,
            })
            .weight(2),
            Choice::exact(ShmAction::WriteAtlasRows {
                slot: 0,
                y_start: 10,
                y_end: 6,
                fill: 0x88,
            }),
            Choice::exact(ShmAction::WriteAtlasRows {
                slot: 0,
                y_start: 0,
                y_end: 17,
                fill: 0x99,
            }),
            Choice::exact(ShmAction::ValidateAndReadCommit {
                slot: 0,
                instance_count: 4,
                dirty_start: 2,
                dirty_end: 6,
                atlas_w: ATLAS_W,
                atlas_h: 8,
            }),
            Choice::exact(ShmAction::ValidateAndReadCommit {
                slot: 0,
                instance_count: 4,
                dirty_start: 8,
                dirty_end: 8,
                atlas_w: 0,
                atlas_h: 0,
            }),
            Choice::exact(ShmAction::ValidateAndReadCommit {
                slot: 0,
                instance_count: 4,
                dirty_start: 2,
                dirty_end: 6,
                atlas_w: 0,
                atlas_h: 8,
            }),
            Choice::exact(ShmAction::ValidateAndReadCommit {
                slot: 0,
                instance_count: 4,
                dirty_start: 10,
                dirty_end: 10,
                atlas_w: ATLAS_W,
                atlas_h: 4,
            }),
            Choice::exact(ShmAction::ReopenReader),
        ]
    }

    fn act(&self, w: &mut World<'_, ()>, action: ShmAction) -> Result<(), Failure> {
        w.send("shm", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<ShmApp>("shm");
        if let Some((ref name, ref msg)) = app.check_err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        // Verify neither slot clobbered the other slot's instances or atlas.
        for slot in 0..RING_SLOTS {
            let count = (app.expected_instances[slot].len() / INSTANCE_BYTE_SIZE) as u32;
            let mut inst = Vec::new();
            app.reader
                .read_slot_instances(slot, count, &mut inst)
                .map_err(|e| Failure::assert("read-slot-inst", format!("{e}")))?;
            if inst != app.expected_instances[slot] {
                return Err(Failure::assert(
                    "slot-isolation-instances",
                    format!("slot {slot} instances were clobbered"),
                ));
            }
            let mut atlas = Vec::new();
            app.reader
                .read_slot_atlas_rows(slot, 0, ATLAS_MAX_H, &mut atlas)
                .map_err(|e| Failure::assert("read-slot-atlas", format!("{e}")))?;
            if atlas != app.expected_atlas[slot] {
                return Err(Failure::assert(
                    "slot-isolation-atlas",
                    format!("slot {slot} atlas was clobbered"),
                ));
            }
        }
        Ok(())
    }
}
