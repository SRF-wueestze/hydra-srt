defmodule HydraSrt.Repo.Migrations.AddHlsFieldsToEndpoints do
  use Ecto.Migration

  @moduledoc "Adds the HLS destination settings (segment length and playlist window) to endpoints."

  def up do
    alter table(:endpoints) do
      add :hls_target_duration, :integer
      add :hls_playlist_length, :integer
    end
  end

  def down do
    alter table(:endpoints) do
      remove :hls_target_duration
      remove :hls_playlist_length
    end
  end
end
