# frozen_string_literal: true

# Builds the crate beside this file as `nupur_json.bundle` / `.so`
# (`rake compile`), as Nupur's own test extension does.
require "mkmf"
require "rb_sys/mkmf"

create_rust_makefile("nupur_json") do |r|
  r.extra_cargo_args = ["--crate-type", "cdylib"]
  r.profile = ENV.fetch("NUPUR_JSON_PROFILE", "release").to_sym
  # `NUPUR_JSON_FEATURES=gc_probe` builds the debugging jig in.
  r.features = ENV.fetch("NUPUR_JSON_FEATURES", "").split(",")
end
