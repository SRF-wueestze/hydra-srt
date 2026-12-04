//! Pure configuration and graph planning for HydraSRT native routes.

pub mod config;
pub mod plan;
pub mod reason;
pub mod representations;

pub use config::{
    parse, BoundedMs, Cidr, DestinationEndpoint, HlsDestination, HlsEndAction, HlsOutputDir,
    HlsPlaylistLength, HlsSegmentSeconds, HlsSource, HlsTargetDurationMs, HlsUri, HostAddress,
    InterfaceName, LatencyMs, LegacyKind, MaxQueueLength, MediaPolicy, NdiBandwidth,
    NdiColorFormat, NdiDestination, NdiSource, NdiTimestampMode, Pbkeylen, PollTimeoutMs, Port,
    ProgramNumber, RouteConfig, RtmpEndpoint, RtmpUri, SourceEndpoint, SrtAccess, SrtDestination,
    SrtMode, SrtSource, SrtUri, UdpEndpoint, HLS_SEGMENT_RETENTION_MARGIN,
};
pub use plan::{
    branch_tracks, plan, BranchPlan, GraphPlan, PlanError, QueueClass, SinkAdapterPlan,
    SourceAdapterPlan, SourcePlan,
};
pub use reason::ErrorCode;
pub use representations::{BranchTracks, MediaKind, RequiredMedia, TrackNeed};
