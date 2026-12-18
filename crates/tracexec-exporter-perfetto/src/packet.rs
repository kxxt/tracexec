//! Abstractions for creating Perfetto trace packet for tracexec events

use std::{
  num::NonZeroUsize,
  sync::Arc,
};

use nix::time::{
  ClockId,
  clock_gettime,
};
use tracexec_core::{
  cli::args::ModifierArgs,
  copy::{
    self,
    CopyTarget,
    SupportedShell,
  },
  event::{
    RuntimeModifier,
    TracerEventDetails,
  },
  proc::{
    BaselineInfo,
    CgroupInfo,
    Fallible,
  },
  timestamp::Timestamp,
  tracer::ProcessExit,
};

use crate::{
  intern::{
    DebugAnnotationInternId,
    ValueInterner,
    da_interned_string,
  },
  producer::TrackUuid,
  proto::{
    BuiltinClock,
    ClockSnapshot,
    DebugAnnotation,
    DebugAnnotationName,
    EventName,
    InternedData,
    InternedString,
    TracePacket,
    TracePacketDefaults,
    TrackDescriptor,
    TrackEvent,
    clock_snapshot::Clock,
    debug_annotation,
    trace_packet::{
      Data,
      OptionalTrustedPacketSequenceId,
      SequenceFlags,
    },
    track_event::{
      self,
      NameField,
    },
  },
};

const TRUSTED_PKT_SEQ_ID: OptionalTrustedPacketSequenceId =
  OptionalTrustedPacketSequenceId::TrustedPacketSequenceId(114514);

fn format_cgroup_annotation(cgroup: &CgroupInfo) -> String {
  match cgroup {
    CgroupInfo::V2 { path } => path.clone(),
    CgroupInfo::V1Only => "cgroupv1 only (cgroupv2 not available)".to_string(),
    CgroupInfo::NotCollected => "Not collected".to_string(),
    CgroupInfo::Error(error) => format!("Error: {}", error),
  }
}

pub struct TracePacketCreator {
  baseline: Arc<BaselineInfo>,
  modifier_args: ModifierArgs,
  da_string_interner: ValueInterner,
  da_name_interner: ValueInterner,
  event_name_interner: ValueInterner,
}

impl TracePacketCreator {
  /// Create a creator and the initial packet that needs to be sent first
  pub fn new(baseline: Arc<BaselineInfo>) -> color_eyre::Result<(Self, TracePacket)> {
    let mut packet = Self::boilerplate();
    // sequence id related
    packet.sequence_flags = Some(SequenceFlags::SeqIncrementalStateCleared as u32);
    packet.previous_packet_dropped = Some(true);
    packet.first_packet_on_sequence = Some(true);
    packet.optional_trusted_packet_sequence_id = Some(TRUSTED_PKT_SEQ_ID);
    packet.trace_packet_defaults = Some(TracePacketDefaults {
      timestamp_clock_id: Some(BuiltinClock::Realtime as u32),
      ..Default::default()
    });
    packet.interned_data = Some(InternedData {
      event_categories: vec![],
      event_names: vec![],
      debug_annotation_names: DebugAnnotationInternId::interned_data(),
      debug_annotation_string_values: vec![],
      ..Default::default()
    });
    // Event timestamps are Unix time. Relate that clock to Perfetto's default
    // BOOTTIME domain using adjacent readings, rather than assuming alignment.
    let boottime = clock_gettime(ClockId::CLOCK_BOOTTIME)?;
    let realtime = clock_gettime(ClockId::CLOCK_REALTIME)?;
    packet.data = Some(Data::ClockSnapshot(ClockSnapshot {
      clocks: vec![
        Clock {
          clock_id: Some(BuiltinClock::Boottime as u32),
          timestamp: Some(boottime.tv_sec() as u64 * 1_000_000_000 + boottime.tv_nsec() as u64),
          ..Default::default()
        },
        Clock {
          clock_id: Some(BuiltinClock::Realtime as u32),
          timestamp: Some(realtime.tv_sec() as u64 * 1_000_000_000 + realtime.tv_nsec() as u64),
          ..Default::default()
        },
      ],
      primary_trace_clock: Some(BuiltinClock::Realtime as i32),
    }));
    #[expect(clippy::unwrap_used)]
    Ok((
      Self {
        modifier_args: ModifierArgs::default(),
        da_string_interner: ValueInterner::new(NonZeroUsize::new(114_514).unwrap(), 1),
        da_name_interner: ValueInterner::new(
          NonZeroUsize::new(10240).unwrap(),
          DebugAnnotationInternId::End as u64 + 1,
        ),
        event_name_interner: ValueInterner::new(NonZeroUsize::new(1024).unwrap(), 1),
        baseline,
      },
      packet,
    ))
  }

  fn boilerplate() -> TracePacket {
    TracePacket {
      optional_trusted_packet_sequence_id: Some(TRUSTED_PKT_SEQ_ID),
      ..Default::default()
    }
  }

  pub fn announce_track(&self, timestamp: Timestamp, track: TrackDescriptor) -> TracePacket {
    let mut packet = Self::boilerplate();
    packet.data = Some(Data::TrackDescriptor(track));
    packet.timestamp = Some(
      timestamp
        .as_nanosecond()
        .try_into()
        .expect("timestamp outside unsigned Unix nanosecond range"),
    );
    packet
  }

  pub fn begin_exec_slice(
    &mut self,
    event_details: &TracerEventDetails,
    track_uuid: TrackUuid,
  ) -> color_eyre::Result<TracePacket> {
    let TracerEventDetails::Exec(event) = event_details else {
      panic!("expected exec event");
    };
    assert_eq!(event.result, 0);
    self.process_exec_event(event_details, track_uuid)
  }

  pub fn add_exec_failure(
    &mut self,
    event_details: &TracerEventDetails,
    track_uuid: TrackUuid,
  ) -> color_eyre::Result<TracePacket> {
    let TracerEventDetails::Exec(event) = event_details else {
      panic!("expected exec event");
    };
    assert_ne!(event.result, 0);
    self.process_exec_event(event_details, track_uuid)
  }

  pub fn process_exec_event(
    &mut self,
    // We need to refactor this TracerEventDetails mess.
    // Technically we only need to use ExecEvent but since we only implemented `text_for_copy`
    // on TracerEventDetails we currently must pass a TracerEventDetails here.
    event_details: &TracerEventDetails,
    track_uuid: TrackUuid,
  ) -> color_eyre::Result<TracePacket> {
    let TracerEventDetails::Exec(event) = event_details else {
      panic!("expected exec event");
    };
    let mut packet = Self::boilerplate();
    packet.timestamp = Some(
      event
        .timestamp
        .as_nanosecond()
        .try_into()
        .expect("timestamp outside unsigned Unix nanosecond range"),
    );
    let mut da_interned_strings: Vec<InternedString> = Vec::new();
    let mut da_interned_names: Vec<DebugAnnotationName> = Vec::new();
    let mut interned_eventname: Option<EventName> = None;
    let debug_annotations = vec![
      DebugAnnotationInternId::Argv.with_array(if let Ok(argv) = event.argv.as_deref() {
        let mut result = vec![];
        for arg in argv {
          result.push(da_interned_string(
            self
              .da_string_interner
              .intern_with(arg.as_ref(), &mut da_interned_strings),
          ));
        }
        result
      } else {
        Vec::new()
      }),
      DebugAnnotationInternId::Filename.with_interned_string(
        self
          .da_string_interner
          .intern_with(event.filename.as_ref(), &mut da_interned_strings),
      ),
      DebugAnnotationInternId::Cwd.with_interned_string(
        self
          .da_string_interner
          .intern_with(event.cwd.as_ref(), &mut da_interned_strings),
      ),
      DebugAnnotationInternId::Cgroup.with_interned_string(self.da_string_interner.intern_with(
        &format_cgroup_annotation(&event.cgroup),
        &mut da_interned_strings,
      )),
      DebugAnnotationInternId::SyscallRet.with_int(event.result),
      DebugAnnotationInternId::Pid.with_uint(event.pid.as_raw() as _),
      DebugAnnotationInternId::Cmdline.with_string(
        copy::text_for_copy(
          event_details,
          &self.baseline,
          CopyTarget::Commandline(SupportedShell::Bash),
          &self.modifier_args,
          RuntimeModifier {
            show_env: true,
            show_cwd: true,
          },
        )
        .to_string(),
      ),
      DebugAnnotationInternId::Env.with_dict({
        if let Ok(env) = event.envp.as_ref() {
          let mut entries = Vec::new();
          for (k, v) in env.iter() {
            entries.push(DebugAnnotation {
              name_field: Some(debug_annotation::NameField::NameIid(
                self
                  .da_name_interner
                  .intern_with(k.as_ref(), &mut da_interned_names),
              )),
              value: Some(debug_annotation::Value::StringValueIid(
                self
                  .da_string_interner
                  .intern_with(v.as_ref(), &mut da_interned_strings),
              )),
              ..Default::default()
            });
          }
          entries
        } else {
          vec![]
        }
      }),
      DebugAnnotationInternId::Fd.with_dict({
        let fds = &event.fdinfo.as_ref().fdinfo;
        let mut entries = Vec::new();
        let mut buffer = itoa::Buffer::new();
        for (k, v) in fds.iter() {
          let fd_num_str = buffer.format(*k);
          entries.push(DebugAnnotation {
            name_field: Some(debug_annotation::NameField::NameIid(
              self
                .da_name_interner
                .intern_with(fd_num_str, &mut da_interned_names),
            )),
            dict_entries: vec![
              DebugAnnotationInternId::Path.with_interned_string(
                self
                  .da_string_interner
                  .intern_with(v.path.as_ref(), &mut da_interned_strings),
              ),
              DebugAnnotationInternId::Flags.with_interned_string({
                self
                  .da_string_interner
                  .intern_owned_with(v.flags.to_string(), &mut da_interned_strings)
              }),
              match &v.pos {
                Fallible::Ok(pos) => DebugAnnotationInternId::Pos.with_uint(*pos as _),
                Fallible::Err(error) => DebugAnnotationInternId::Pos.with_interned_string(
                  self
                    .da_string_interner
                    .intern_with(<&'static str>::from(error), &mut da_interned_strings),
                ),
              },
              match &v.mnt_id {
                Fallible::Ok(mnt_id) => DebugAnnotationInternId::MountId.with_int(*mnt_id as _),
                Fallible::Err(error) => DebugAnnotationInternId::MountId.with_interned_string(
                  self
                    .da_string_interner
                    .intern_with(<&'static str>::from(error), &mut da_interned_strings),
                ),
              },
              DebugAnnotationInternId::Mount.with_interned_string(
                self
                  .da_string_interner
                  .intern_with(v.mnt.as_ref(), &mut da_interned_strings),
              ),
              DebugAnnotationInternId::Extra.with_array({
                let mut extras = vec![];
                for extra in v.extra.iter() {
                  extras.push(da_interned_string(
                    self
                      .da_string_interner
                      .intern_with(extra.as_ref(), &mut da_interned_strings),
                  ));
                }
                extras
              }),
              match &v.ino {
                Fallible::Ok(ino) => DebugAnnotationInternId::Inode.with_uint(*ino),
                Fallible::Err(error) => DebugAnnotationInternId::Inode.with_interned_string(
                  self
                    .da_string_interner
                    .intern_with(<&'static str>::from(error), &mut da_interned_strings),
                ),
              },
            ],
            ..Default::default()
          });
        }
        entries
      }),
      DebugAnnotationInternId::Interpreter.with_array({
        let mut intps = Vec::new();
        for intp in event.interpreter.as_deref().unwrap_or_default().iter() {
          intps.push(da_interned_string(
            self
              .da_string_interner
              .intern_owned_with(intp.to_string(), &mut da_interned_strings),
          ));
        }
        intps
      }),
      DebugAnnotationInternId::Cred.with_dict({
        if let Ok(cred) = &event.cred {
          vec![
            DebugAnnotationInternId::RealUid.with_uint(cred.uid_real as _),
            DebugAnnotationInternId::EffectiveUid.with_uint(cred.uid_effective as _),
            DebugAnnotationInternId::SavedUid.with_uint(cred.uid_saved_set as _),
            DebugAnnotationInternId::FsUid.with_uint(cred.uid_fs as _),
            DebugAnnotationInternId::RealGid.with_uint(cred.gid_real as _),
            DebugAnnotationInternId::EffectiveGid.with_uint(cred.gid_effective as _),
            DebugAnnotationInternId::SavedGid.with_uint(cred.gid_saved_set as _),
            DebugAnnotationInternId::FsGid.with_uint(cred.gid_fs as _),
            DebugAnnotationInternId::Groups.with_array(
              cred
                .groups
                .iter()
                .copied()
                .map(|g| DebugAnnotation {
                  value: Some(debug_annotation::Value::UintValue(g as _)),
                  ..Default::default()
                })
                .collect(),
            ),
          ]
        } else {
          Vec::new()
        }
      }),
    ];
    let track_event = TrackEvent {
      r#type: Some(if event.result == 0 {
        track_event::Type::SliceBegin
      } else {
        track_event::Type::Instant
      } as i32),
      track_uuid: Some(track_uuid.into_inner()),

      debug_annotations,
      name_field: Some(NameField::NameIid(
        match self.event_name_interner.intern(
          event
            .argv
            .as_deref()
            .ok()
            .and_then(|v| v.first())
            .unwrap_or(&event.filename)
            .as_ref(),
        ) {
          Ok(iid) => iid,
          Err(value) => {
            let iid = value.iid;
            interned_eventname = Some(value.into());
            iid
          }
        },
      )),
      // category_iids: todo!(),
      // log_message: todo!(),
      // categories: todo!(),
      // flow_ids: todo!(),
      // terminating_flow_ids: todo!(),
      ..Default::default()
    };
    packet.data = Some(Data::TrackEvent(track_event));
    if !da_interned_strings.is_empty()
      || !da_interned_names.is_empty()
      || interned_eventname.is_some()
    {
      packet.interned_data = Some(InternedData {
        event_names: interned_eventname.into_iter().collect(),
        debug_annotation_string_values: da_interned_strings,
        debug_annotation_names: da_interned_names,
        ..Default::default()
      });
    }
    Ok(packet)
  }

  pub fn end_exec_slice(
    &self,
    info: SliceEndInfo,
    timestamp: Timestamp,
    track_uuid: TrackUuid,
  ) -> color_eyre::Result<TracePacket> {
    let mut packet = Self::boilerplate();
    packet.timestamp = Some(
      timestamp
        .as_nanosecond()
        .try_into()
        .expect("timestamp outside unsigned Unix nanosecond range"),
    );
    let mut debug_annotations = vec![DebugAnnotationInternId::EndReason.with_string(
      info.end_reason().to_string(), // TODO: intern this
    )];
    match info {
      SliceEndInfo::Detached | SliceEndInfo::Error | SliceEndInfo::Exec => {}
      SliceEndInfo::Exited(ProcessExit::Code(code)) => {
        debug_annotations.push(DebugAnnotationInternId::ExitCode.with_int(code as _));
      }
      SliceEndInfo::Exited(ProcessExit::Signal(sig)) => {
        debug_annotations.push(DebugAnnotationInternId::ExitSignal.with_string(sig.to_string()));
      }
    }
    let track_event = TrackEvent {
      r#type: Some(track_event::Type::SliceEnd as i32),
      track_uuid: Some(track_uuid.into_inner()),
      debug_annotations,
      name_field: None,
      // category_iids: todo!(),
      // log_message: todo!(),
      // categories: todo!(),
      // flow_ids: todo!(),
      // terminating_flow_ids: todo!(),
      ..Default::default()
    };
    packet.data = Some(Data::TrackEvent(track_event));
    Ok(packet)
  }
}

pub enum SliceEndInfo {
  Exec,
  Detached,
  Exited(ProcessExit),
  #[allow(unused)]
  Error,
}

impl SliceEndInfo {
  pub fn end_reason(&self) -> &'static str {
    match self {
      Self::Exec => "exec",
      Self::Detached => "detached",
      Self::Error => "error",
      Self::Exited(ProcessExit::Code(_)) => "exited",
      Self::Exited(ProcessExit::Signal(_)) => "signaled",
    }
  }
}

#[cfg(test)]
mod tests {
  use std::{
    collections::BTreeMap,
    sync::Arc,
  };

  use nix::{
    errno::Errno,
    sys::time::TimeValLike,
    time::{
      ClockId,
      clock_gettime,
    },
    unistd::Pid,
  };
  use test_that::prelude::*;
  use tracexec_core::{
    event::{
      ExecEvent,
      ExecSyscall,
      OutputMsg,
      TracerEventDetails,
    },
    proc::{
      BaselineInfo,
      CgroupError,
      CgroupInfo,
      Cred,
      FileDescriptorInfoCollection,
      cached_str,
    },
    timestamp::ts_from_boot_ns,
  };

  use super::{
    TracePacketCreator,
    format_cgroup_annotation,
  };
  use crate::{
    intern::DebugAnnotationInternId,
    producer::TrackUuid,
    proto::{
      BuiltinClock,
      debug_annotation::{
        NameField as DebugNameField,
        Value,
      },
      trace_packet::Data,
    },
  };

  #[test]
  fn test_initial_packet_relates_boottime_to_event_clock() {
    let baseline = Arc::new(BaselineInfo::new().unwrap());
    let boottime_before = clock_gettime(ClockId::CLOCK_BOOTTIME).unwrap();
    let realtime_before = clock_gettime(ClockId::CLOCK_REALTIME).unwrap();
    let (_, initial) = TracePacketCreator::new(baseline).unwrap();
    let boottime_after = clock_gettime(ClockId::CLOCK_BOOTTIME).unwrap();
    let realtime_after = clock_gettime(ClockId::CLOCK_REALTIME).unwrap();

    let event_clock = initial.trace_packet_defaults.unwrap().timestamp_clock_id;
    assert_eq!(event_clock, Some(BuiltinClock::Realtime as u32));
    let Some(Data::ClockSnapshot(snapshot)) = initial.data else {
      panic!("expected initial clock snapshot");
    };
    assert_eq!(
      snapshot.primary_trace_clock,
      Some(BuiltinClock::Realtime as i32)
    );

    // Both clock domains must have real nanosecond readings in the same
    // snapshot. Selecting a primary clock alone does not connect them.
    for (clock_id, before, after) in [
      (BuiltinClock::Boottime, boottime_before, boottime_after),
      (BuiltinClock::Realtime, realtime_before, realtime_after),
    ] {
      let clock = snapshot
        .clocks
        .iter()
        .find(|clock| clock.clock_id == Some(clock_id as u32))
        .expect("missing clock relationship");
      let timestamp = clock.timestamp.expect("missing clock reading");
      assert!(
        (before.num_nanoseconds() as u64..=after.num_nanoseconds() as u64).contains(&timestamp)
      );
      assert!(!clock.is_incremental.unwrap_or(false));
      assert_eq!(clock.unit_multiplier_ns.unwrap_or(1), 1);
    }
  }

  fn make_exec_event(cgroup: CgroupInfo) -> TracerEventDetails {
    TracerEventDetails::Exec(Box::new(ExecEvent {
      syscall: ExecSyscall::Execve,
      exec_pid: Pid::from_raw(1234),
      pid: Pid::from_raw(1234),
      cwd: OutputMsg::from(cached_str("/tmp")),
      comm: cached_str("cmd"),
      filename: OutputMsg::from(cached_str("/bin/echo")),
      argv: Arc::new(Ok(vec![OutputMsg::from(cached_str("/bin/echo"))])),
      envp: Arc::new(Ok(BTreeMap::new())),
      has_dash_env: false,
      cred: Ok(Cred::default()),
      interpreter: None,
      env_diff: Err(Errno::EPERM),
      fdinfo: Arc::new(FileDescriptorInfoCollection::default()),
      result: 0,
      timestamp: ts_from_boot_ns(0),
      parent: None,
      cgroup,
    }))
  }

  #[test]
  fn exported_timestamps_preserve_unix_nanoseconds() {
    let (mut creator, _) = TracePacketCreator::new(Arc::new(BaselineInfo::new().unwrap())).unwrap();
    let timestamp = "2025-01-01T05:30:00.123456789+05:30".parse().unwrap();
    let expected = Some(1_735_689_600_123_456_789);
    let mut event = make_exec_event(CgroupInfo::NotCollected);
    let TracerEventDetails::Exec(exec) = &mut event else {
      unreachable!()
    };
    exec.timestamp = timestamp;
    assert_eq!(
      creator
        .announce_track(timestamp, Default::default())
        .timestamp,
      expected
    );
    assert_eq!(
      creator
        .process_exec_event(&event, TrackUuid::new(1))
        .unwrap()
        .timestamp,
      expected
    );
    assert_eq!(
      creator
        .end_exec_slice(super::SliceEndInfo::Exec, timestamp, TrackUuid::new(1))
        .unwrap()
        .timestamp,
      expected
    );
  }

  #[test]
  fn test_format_cgroup_annotation_uses_path_or_state() {
    assert_eq!(
      format_cgroup_annotation(&CgroupInfo::V2 {
        path: "/user.slice/session.scope".to_string(),
      }),
      "/user.slice/session.scope"
    );
    assert_eq!(
      format_cgroup_annotation(&CgroupInfo::NotCollected),
      "Not collected"
    );
    assert_eq!(
      format_cgroup_annotation(&CgroupInfo::Error(CgroupError::CgroupIdNotFound)),
      format!("Error: {}", CgroupError::CgroupIdNotFound)
    );
  }

  #[test]
  fn test_process_exec_event_includes_cgroup_debug_annotation() {
    let baseline = Arc::new(BaselineInfo::new().unwrap());
    let (mut creator, _initial) = TracePacketCreator::new(baseline).unwrap();
    let packet = creator
      .process_exec_event(
        &make_exec_event(CgroupInfo::V2 {
          path: "/user.slice/test.scope".to_string(),
        }),
        TrackUuid::new(1),
      )
      .unwrap();

    let Some(Data::TrackEvent(track_event)) = packet.data else {
      panic!("expected track event packet");
    };

    let cgroup = track_event
      .debug_annotations
      .iter()
      .find(|annotation| {
        annotation.name_field
          == Some(DebugNameField::NameIid(
            DebugAnnotationInternId::Cgroup as u64,
          ))
      })
      .expect("missing cgroup debug annotation");

    let Some(Value::StringValueIid(iid)) = cgroup.value.as_ref() else {
      panic!("expected interned string value for cgroup annotation");
    };

    assert_that!(
      packet.interned_data.as_ref().and_then(|data| {
        data
          .debug_annotation_string_values
          .iter()
          .find(|s| s.iid == Some(*iid))
          .and_then(|s| s.str.as_deref())
          .and_then(|s| String::from_utf8(s.to_vec()).ok())
      }),
      some(eq(format_cgroup_annotation(&CgroupInfo::V2 {
        path: "/user.slice/test.scope".to_string(),
      }))),
    );
  }
}
