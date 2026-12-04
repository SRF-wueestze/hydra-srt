defmodule HydraSrtWeb.HlsController do
  @moduledoc """
  Serves the playlist and segments an HLS destination writes to local disk.

  The route is public so players can fetch it without a bearer token; the destination UUID in
  the URL acts as the capability. Only the exact file names the native sink produces are
  served, and the directory is derived from the id, so no request can reach another path.
  """

  use HydraSrtWeb, :controller

  alias HydraSrt.Hls

  @playlist_cache "no-cache, no-store, must-revalidate"
  @segment_cache "public, max-age=30"

  def show(conn, %{"destination_id" => destination_id, "file" => file}) do
    with true <- Hls.servable_file?(file),
         {:ok, dir} <- Hls.directory(destination_id),
         path = Path.join(dir, file),
         {:ok, %File.Stat{type: :regular, size: size}} <- File.stat(path) do
      conn
      |> put_resp_header("access-control-allow-origin", "*")
      |> put_resp_header("cache-control", cache_control(file))
      |> put_resp_content_type(Hls.content_type(file), nil)
      |> send_file(200, path, 0, size)
    else
      _ ->
        conn
        |> put_resp_header("access-control-allow-origin", "*")
        |> send_resp(404, "")
    end
  end

  def options(conn, _params) do
    conn
    |> put_resp_header("access-control-allow-origin", "*")
    |> put_resp_header("access-control-allow-methods", "GET, HEAD, OPTIONS")
    |> send_resp(204, "")
  end

  @doc false
  @spec cache_control(String.t()) :: String.t()
  def cache_control("index.m3u8"), do: @playlist_cache
  def cache_control(_segment), do: @segment_cache
end
