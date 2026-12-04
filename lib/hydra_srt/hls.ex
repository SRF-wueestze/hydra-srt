defmodule HydraSrt.Hls do
  @moduledoc """
  Where HLS destination output lives on disk and which files may be served.

  The native pipeline writes `index.m3u8` and `segmentNNNNN.ts` into one directory per HLS
  destination. That directory is always derived here from the destination id and the
  operator-controlled `HLS_OUTPUT_DIR`; it is never taken from API input, so a destination
  cannot point the pipeline (which deletes stale files in it) at an arbitrary path.
  """

  @playlist_file "index.m3u8"
  @segment_pattern ~r/\Asegment\d{5}\.ts\z/
  @uuid_pattern ~r/\A[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\z/

  @doc "Absolute root directory that holds one sub-directory per HLS destination."
  @spec output_root() :: String.t()
  def output_root do
    case Application.get_env(:hydra_srt, :hls_output_dir) do
      dir when is_binary(dir) and dir != "" -> Path.expand(dir)
      _ -> Path.join([System.tmp_dir!(), "hydra_srt", "hls"])
    end
  end

  @doc "Whether `id` has the shape of a destination id (UUID); guards path building."
  @spec valid_destination_id?(term()) :: boolean()
  def valid_destination_id?(id) when is_binary(id), do: Regex.match?(@uuid_pattern, id)
  def valid_destination_id?(_), do: false

  @doc "Output directory of one destination, or `:error` for an id that is not a UUID."
  @spec directory(term()) :: {:ok, String.t()} | :error
  def directory(id) do
    if valid_destination_id?(id) do
      {:ok, Path.join(output_root(), String.downcase(id))}
    else
      :error
    end
  end

  @doc "True only for the playlist name and segment names the native sink produces."
  @spec servable_file?(term()) :: boolean()
  def servable_file?(@playlist_file), do: true
  def servable_file?(file) when is_binary(file), do: Regex.match?(@segment_pattern, file)
  def servable_file?(_), do: false

  @doc "Content type for a servable file name."
  @spec content_type(String.t()) :: String.t()
  def content_type(@playlist_file), do: "application/vnd.apple.mpegurl"
  def content_type(_segment), do: "video/mp2t"

  @doc "Relative playback path of a destination's playlist."
  @spec playlist_path(String.t()) :: String.t()
  def playlist_path(id), do: "/hls/#{String.downcase(id)}/#{@playlist_file}"

  @doc "Removes a destination's output directory. Missing directories are fine."
  @spec cleanup(term()) :: :ok
  def cleanup(id) do
    case directory(id) do
      {:ok, dir} ->
        _ = File.rm_rf(dir)
        :ok

      :error ->
        :ok
    end
  end
end
