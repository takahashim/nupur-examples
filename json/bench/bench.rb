# frozen_string_literal: true

# NupurJSON against the json gem and Oj, on json's own benchmark corpora
# (https://github.com/ruby/json/tree/master/benchmark/data):
#
#   CORPUS=/path/to/data bundle exec ruby -I tmp/$(ruby -e 'print RUBY_VERSION') bench/bench.rb
#
# Each row is iterations per second (higher is better). Oj runs in :strict
# mode to parse and :compat mode to generate, its modes closest to json's;
# on canada.json its answer differs from json's (Float digits), so that row
# is not a like-for-like comparison.

require "benchmark/ips"
require "json"
require "oj"
require "nupur_json"

corpus = ENV.fetch("CORPUS") { abort "set CORPUS to the directory of the .json files" }
files = Dir[File.join(corpus, "*.json")].sort
abort "no .json files in #{corpus}" if files.empty?

time = Float(ENV.fetch("TIME", "3"))
results = []

def ips(label, time, &blk)
  report = Benchmark.ips(quiet: true) do |x|
    x.config(warmup: 1, time: time)
    x.report(label, &blk)
  end
  report.entries.first.ips
end

files.each do |f|
  name = File.basename(f, ".json")
  src = File.read(f)
  obj = JSON.parse(src)
  rows = {
    "parse" => {
      "json" => -> { JSON.parse(src) },
      "oj" => -> { Oj.load(src, mode: :strict) },
      "nupur" => -> { NupurJSON.parse(src) },
    },
    "generate" => {
      "json" => -> { JSON.generate(obj) },
      "oj" => -> { Oj.dump(obj, mode: :compat) },
      "nupur" => -> { NupurJSON.generate(obj) },
    },
    "generate strict" => {
      "json" => -> { JSON.generate(obj, strict: true) },
      "nupur" => -> { NupurJSON.generate(obj, strict: true) },
    },
    "pretty" => {
      "json" => -> { JSON.pretty_generate(obj) },
      "nupur" => -> { NupurJSON.pretty_generate(obj) },
    },
  }
  rows.each do |op, impls|
    r = impls.transform_values { |blk| ips("#{name} #{op}", time, &blk) }
    results << [name, op, r]
    $stderr.puts format("%-13s %-16s %s", name, op, r.map { |k, v| "#{k}=#{v.round(1)}" }.join(" "))
  end
end

puts "| corpus | operation | json (i/s) | oj (i/s) | nupur (i/s) | nupur / json |"
puts "| --- | --- | ---: | ---: | ---: | ---: |"
results.each do |name, op, r|
  oj = r["oj"] ? r["oj"].round(1) : "-"
  puts "| #{name} | #{op} | #{r["json"].round(1)} | #{oj} | #{r["nupur"].round(1)} | #{(r["nupur"] / r["json"]).round(2)}x |"
end
