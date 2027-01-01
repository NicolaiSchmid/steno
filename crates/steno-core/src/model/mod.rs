//! The domain types and their row encodings, plus the value types the
//! pipeline boundaries exchange and the calendar events a recording is named
//! after.

mod audio;
mod audio_buffer;
mod calendar;
mod delivery;
mod derived_uuid;
mod events;
mod handover;
mod language;
mod llm;
mod meeting;
mod people;
mod settings;
mod speech;
mod stage;
mod stage_io;
mod summary;
mod tasks;
mod template;
mod transcript;

pub use audio::{
    AudioAsset, AudioFormat, AudioRetention, AudioRetentionKind, EMPTY_LANE_MAXIMUM_SECONDS,
    results_need_the_audio,
};
pub use audio_buffer::{AudioBuffer16k, AudioDamage};
pub use calendar::{
    CALENDAR_LOOKAHEAD, CalendarAttendee, CalendarEvent, HANDOVER, LAST_MINUTE, LONGEST_CALL,
    pick_event,
};
pub use delivery::{
    DeliveredFile, Delivery, DeliveryReceipt, DeliveryStatus, DeliveryStatusKind, FileOwnership,
    RemoteItem,
};
pub use derived_uuid::{derived_uuid, me_speaker_id, room_speaker_id};
pub use events::{MeetingEvent, MeetingOperation, ProcessingProgress};
pub use handover::{
    HandoverReceipt, HandoverState, HandoverStateKind, PairedDevice, RecordingMetadata,
};
pub use language::LanguageTag;
pub use llm::{
    LlmFinishReason, LlmMessage, LlmRequest, LlmResponse, LlmResponseFormat, LlmResponseFormatKind,
    LlmRole, LlmUsage,
};
pub use meeting::{
    Meeting, MeetingSource, MeetingState, MeetingStateKind, RecordingEndReason,
    RecordingEndReasonKind, TitleOrigin,
};
pub use people::{
    Embedding, NOT_A_PERSON, Participant, ParticipantRole, Person, Speaker, SpeakerAssignment,
    SpeakerAssignmentKind, SpeakerMatch, SpeakerNameSuggestion, TimeRange, VoiceStrength,
    fold_name,
};
pub use settings::{JuneSettings, LlmProvider, ObsidianSettings, Settings};
pub use speech::{
    ClusterChunk, DiarizationResult, RawSegment, SpeakerCluster, SpeakerTurn, TimedWord, WordTiming,
};
pub use stage::{PipelineStage, StageRate};
pub use stage_io::{
    CleanupInput, CleanupOutput, MeetingExport, SummaryInput, SummaryOutput, TitleInput,
    TitleOutput,
};
pub use summary::{SummaryBullet, SummaryDocument, SummarySection};
pub use tasks::{Decision, MeetingTask, TaskPriority};
pub use template::{SummaryTemplate, TemplateSection};
pub use transcript::{AudioLane, TranscriptSegment};
