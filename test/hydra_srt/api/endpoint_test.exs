defmodule HydraSrt.Api.EndpointTest do
  use ExUnit.Case

  alias HydraSrt.Api.Endpoint
  alias HydraSrt.Db

  test "source changeset stores access lists as JSON and defaults limit_access" do
    changeset =
      Endpoint.source_changeset(%Endpoint{}, %{
        "route_id" => Ecto.UUID.generate(),
        "position" => 0,
        "schema" => "SRT",
        "mode" => "listener",
        "allowed_list" => [" 127.0.0.1 ", "10.10.0.0/16", ""],
        "denied_list" => ["192.0.2.10"]
      })

    assert changeset.valid?

    assert Jason.decode!(Ecto.Changeset.get_change(changeset, :allowed_list)) == [
             "127.0.0.1",
             "10.10.0.0/16"
           ]

    assert Jason.decode!(Ecto.Changeset.get_change(changeset, :denied_list)) == ["192.0.2.10"]
    assert Ecto.Changeset.get_field(changeset, :limit_access) == false
  end

  test "source changeset accepts IPv6 CIDR access list entries" do
    changeset =
      Endpoint.source_changeset(%Endpoint{}, %{
        "route_id" => Ecto.UUID.generate(),
        "position" => 0,
        "schema" => "SRT",
        "mode" => "listener",
        "limit_access" => true,
        "allowed_list" => ["2001:db8::/32"],
        "denied_list" => ["fe80::1"]
      })

    assert changeset.valid?
  end

  test "source changeset rejects malformed access list entries" do
    changeset =
      Endpoint.source_changeset(%Endpoint{}, %{
        "route_id" => Ecto.UUID.generate(),
        "position" => 0,
        "schema" => "SRT",
        "mode" => "listener",
        "limit_access" => true,
        "allowed_list" => ["not-an-ip"]
      })

    refute changeset.valid?

    assert {"must contain only IP addresses or CIDR ranges", _} =
             changeset.errors[:allowed_list]
  end

  test "decode_ip_access_list returns API list values from stored JSON" do
    assert Endpoint.decode_ip_access_list(~s(["127.0.0.1","10.0.0.0/8"])) == [
             "127.0.0.1",
             "10.0.0.0/8"
           ]
  end

  test "source_to_map returns access lists as arrays" do
    source = %Endpoint{
      id: Ecto.UUID.generate(),
      route_id: Ecto.UUID.generate(),
      enabled: true,
      schema: "SRT",
      allowed_list: ~s(["127.0.0.1"]),
      denied_list: ~s(["192.0.2.10"]),
      limit_access: true
    }

    mapped = Db.source_to_map(source)

    assert mapped["allowed_list"] == ["127.0.0.1"]
    assert mapped["denied_list"] == ["192.0.2.10"]
    assert mapped["limit_access"] == true
  end

  test "HLS destination changeset applies defaults" do
    changeset =
      Endpoint.destination_changeset(%Endpoint{}, %{
        "route_id" => Ecto.UUID.generate(),
        "schema" => "HLS",
        "name" => "Playout"
      })

    assert changeset.valid?
    assert Ecto.Changeset.get_field(changeset, :hls_target_duration) == 2
    assert Ecto.Changeset.get_field(changeset, :hls_playlist_length) == 6
  end

  test "HLS destination changeset enforces the segment and playlist ranges" do
    base = %{"route_id" => Ecto.UUID.generate(), "schema" => "HLS"}

    for {field, value} <- [
          {"hls_target_duration", 0},
          {"hls_target_duration", 31},
          {"hls_playlist_length", 2},
          {"hls_playlist_length", 121}
        ] do
      changeset = Endpoint.destination_changeset(%Endpoint{}, Map.put(base, field, value))
      refute changeset.valid?, "#{field}=#{value} should be rejected"
      assert Keyword.has_key?(changeset.errors, String.to_existing_atom(field))
    end

    changeset =
      Endpoint.destination_changeset(
        %Endpoint{},
        Map.merge(base, %{"hls_target_duration" => 30, "hls_playlist_length" => 120})
      )

    assert changeset.valid?
  end

  test "HLS settings are cleared for other destinations and are not a source schema" do
    changeset =
      Endpoint.destination_changeset(%Endpoint{}, %{
        "route_id" => Ecto.UUID.generate(),
        "schema" => "UDP",
        "address" => "127.0.0.1",
        "port" => 5000,
        "hls_target_duration" => 5
      })

    assert Ecto.Changeset.get_field(changeset, :hls_target_duration) == nil

    source =
      Endpoint.source_changeset(%Endpoint{}, %{
        "route_id" => Ecto.UUID.generate(),
        "position" => 0,
        "schema" => "HLS"
      })

    refute source.valid?
  end
end
