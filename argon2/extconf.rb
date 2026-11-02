# frozen_string_literal: true

# Builds the crate beside this file as `nupur_argon2.bundle` / `.so`
# (`rake compile`), as Nupur's own test extension does.
require "mkmf"
require "rb_sys/mkmf"

create_rust_makefile("nupur_argon2") do |r|
  r.extra_cargo_args = ["--crate-type", "cdylib"]
  r.profile = ENV.fetch("NUPUR_ARGON2_PROFILE", "release").to_sym
end
