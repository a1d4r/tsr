/** Zero counters and unknown fields are left out by the server. */
export type Torrent = {
  title: string;
  category: string;
  poster: string;
  data?: string;
  /** Unix time of adding, seconds. */
  timestamp: number;
  name?: string;
  hash: string;
  stat: TorrentState;
  stat_string: string;
  loaded_size?: number;
  torrent_size?: number;
  preloaded_bytes?: number;
  preload_size?: number;
  /** Bytes per second. */
  download_speed?: number;
  upload_speed?: number;
  total_peers?: number;
  pending_peers?: number;
  active_peers?: number;
  connected_seeders?: number;
  half_open_peers?: number;
  /** Where it is stored; not there if only in memory. */
  storage?: Storage;
  /** Bytes of it stored so far. */
  stored_size?: number;
  storage_path?: string;
  /** Why storing or reading fails now. The server goes on trying. */
  storage_error?: string;
  /** Why nothing comes though it is wanted, once that has lasted. */
  trouble?: Trouble;
  bytes_written?: number;
  bytes_read?: number;
  /** Known once the torrent is open and peers have described it. */
  file_stats?: Array<TorrentFile>;
};

/** No tracker answers, nobody has it, no peer lets us in, those that do send nothing. */
export type Trouble = "trackers" | "nobody" | "unreachable" | "stalled";

export type Storage = "folder" | "s3";

/** 1 asks peers for the files, 2 preloads, 3 works, 5 is closed and only kept in the list. */
export type TorrentState = 1 | 2 | 3 | 5;

export type TorrentFile = {
  /** From 1; `index` in links and `file_index` in what was watched. */
  id: number;
  path: string;
  length?: number;
};

export type Details = {
  title: string;
  category: string;
  poster: string;
};

export type CachePiece = {
  Id: number;
  Length: number;
  Size: number;
  Completed: boolean;
  Priority: number;
};

/** Piece numbers: the window a reader keeps, and where it is. */
export type CacheReader = {
  Start: number;
  End: number;
  Reader: number;
};

/** An empty object while the torrent is closed. */
export type Cache = {
  Hash?: string;
  Capacity?: number;
  Filled?: number;
  PiecesLength?: number;
  PiecesCount?: number;
  Torrent?: Torrent;
  /** Only pieces that hold something, by their number. */
  Pieces?: Record<string, CachePiece>;
  Readers?: Array<CacheReader>;
};

export type Viewed = {
  hash: string;
  file_index: number;
  /** Seconds; 0 when it was watched to the end or nobody has told. */
  timecode: number;
};

/** Whether to use something; `auto` as far as it is possible. */
export type Mode = "off" | "auto" | "on";

export type Settings = {
  listen: string;
  listen_tls: string | null;
  cert: string | null;
  key: string | null;
  auth: string | null;
  no_auth: boolean;
  hosts: Array<string>;
  /** MiB. */
  cache: number;
  /** The percentage of the cache for what is not watched yet. */
  read_ahead: number;
  /** Whether the next two say how much is kept, the cache being the most that takes. */
  by_time: boolean;
  /** Seconds of a film. */
  seconds_ahead: number;
  seconds_behind: number;
  /** MiB. */
  preload: number;
  connections: number;
  /** Seconds. */
  disconnect_timeout: number;
  /** KiB/s. */
  download_limit: number | null;
  /** KiB/s; 0 turns uploads off. */
  upload_limit: number | null;
  dht: boolean;
  pex: boolean;
  utp: boolean;
  encryption: Mode;
  ipv6: Mode;
  trackers: Array<string> | null;
  downloads: string;
  s3_endpoint: string | null;
  s3_region: string | null;
  s3_bucket: string | null;
  s3_prefix: string | null;
  s3_access_key: string | null;
  s3_secret_key: string | null;
};

export type SettingKey = keyof Settings;
export type SettingSource = "default" | "file" | "env" | "flag";

export type Setting<T> = {
  value: T;
  default: T;
  source: SettingSource;
  /** Takes effect without a restart. */
  live: boolean;
};

export type SettingsDocument = {
  version: string;
  file: string;
  writable: boolean;
  reason?: "read_only" | "denied";
  /** MiB there are for the server, if that is known. */
  memory?: number;
  restart_needed: boolean;
  settings: { [K in SettingKey]: Setting<Settings[K]> };
};

/** `null` returns a setting to its default. */
export type SettingsChange = { [K in SettingKey]?: Settings[K] | null };
