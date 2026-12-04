defmodule HydraSrt.HlsTest do
  use ExUnit.Case, async: false

  alias HydraSrt.Hls

  @id "0b9f3a52-6a47-4c3e-9d63-2f0c6e0b1a11"

  setup do
    previous = Application.get_env(:hydra_srt, :hls_output_dir, :__unset__)
    root = Path.join(System.tmp_dir!(), "hls_test_#{System.unique_integer([:positive])}")
    Application.put_env(:hydra_srt, :hls_output_dir, root)

    on_exit(fn ->
      File.rm_rf(root)

      case previous do
        :__unset__ -> Application.delete_env(:hydra_srt, :hls_output_dir)
        value -> Application.put_env(:hydra_srt, :hls_output_dir, value)
      end
    end)

    {:ok, root: root}
  end

  test "directory is derived from the output root and the destination id", %{root: root} do
    assert {:ok, dir} = Hls.directory(@id)
    assert dir == Path.join(Path.expand(root), @id)
  end

  test "directory rejects ids that are not UUIDs" do
    assert :error = Hls.directory("../etc")
    assert :error = Hls.directory("dest1")
    assert :error = Hls.directory(nil)
  end

  test "only the playlist and numbered segments are servable" do
    assert Hls.servable_file?("index.m3u8")
    assert Hls.servable_file?("segment00042.ts")
    refute Hls.servable_file?("segment42.ts")
    refute Hls.servable_file?("../index.m3u8")
    refute Hls.servable_file?("index.m3u8.tmp")
    refute Hls.servable_file?("other.ts")
    refute Hls.servable_file?(nil)
  end

  test "content types match the file kind" do
    assert Hls.content_type("index.m3u8") == "application/vnd.apple.mpegurl"
    assert Hls.content_type("segment00001.ts") == "video/mp2t"
  end

  test "cleanup removes the destination directory and tolerates a missing one" do
    {:ok, dir} = Hls.directory(@id)
    File.mkdir_p!(dir)
    File.write!(Path.join(dir, "index.m3u8"), "#EXTM3U")

    assert :ok = Hls.cleanup(@id)
    refute File.exists?(dir)
    assert :ok = Hls.cleanup(@id)
    assert :ok = Hls.cleanup("not-a-uuid")
  end
end
