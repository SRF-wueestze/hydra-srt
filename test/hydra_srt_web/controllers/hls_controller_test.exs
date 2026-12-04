defmodule HydraSrtWeb.HlsControllerTest do
  use HydraSrtWeb.ConnCase, async: false

  alias HydraSrt.Hls

  @id "0b9f3a52-6a47-4c3e-9d63-2f0c6e0b1a11"

  setup do
    previous = Application.get_env(:hydra_srt, :hls_output_dir, :__unset__)
    root = Path.join(System.tmp_dir!(), "hls_ctrl_test_#{System.unique_integer([:positive])}")
    Application.put_env(:hydra_srt, :hls_output_dir, root)
    {:ok, dir} = Hls.directory(@id)
    File.mkdir_p!(dir)
    File.write!(Path.join(dir, "index.m3u8"), "#EXTM3U\n")
    File.write!(Path.join(dir, "segment00000.ts"), <<0x47, 0, 0, 0>>)
    File.write!(Path.join(dir, "secret.txt"), "nope")

    on_exit(fn ->
      File.rm_rf(root)

      case previous do
        :__unset__ -> Application.delete_env(:hydra_srt, :hls_output_dir)
        value -> Application.put_env(:hydra_srt, :hls_output_dir, value)
      end
    end)

    :ok
  end

  test "serves the playlist without authentication and without caching", %{conn: conn} do
    conn = get(conn, "/hls/#{@id}/index.m3u8")

    assert response(conn, 200) == "#EXTM3U\n"
    assert get_resp_header(conn, "content-type") == ["application/vnd.apple.mpegurl"]
    assert get_resp_header(conn, "access-control-allow-origin") == ["*"]
    assert [cache] = get_resp_header(conn, "cache-control")
    assert cache =~ "no-cache"
  end

  test "serves segments as mpeg-ts", %{conn: conn} do
    conn = get(conn, "/hls/#{@id}/segment00000.ts")

    assert response(conn, 200) == <<0x47, 0, 0, 0>>
    assert get_resp_header(conn, "content-type") == ["video/mp2t"]
  end

  test "answers 404 for files outside the allowed names", %{conn: conn} do
    assert conn |> get("/hls/#{@id}/secret.txt") |> response(404)
  end

  test "answers 404 for unknown destinations and malformed ids", %{conn: conn} do
    assert conn |> get("/hls/11111111-1111-4111-8111-111111111111/index.m3u8") |> response(404)
    assert conn |> get("/hls/not-a-uuid/index.m3u8") |> response(404)
  end

  test "answers CORS preflight", %{conn: conn} do
    conn = options(conn, "/hls/#{@id}/index.m3u8")
    assert response(conn, 204)
    assert get_resp_header(conn, "access-control-allow-origin") == ["*"]
  end
end
