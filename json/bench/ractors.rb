# frozen_string_literal: true

# JSON Lines through Ractors: documents (twitter's statuses, one per line,
# repeated) each read for three fields, in one Ractor or spread over
# several. CORPUS names the directory of json's benchmark data.
#
#   CORPUS=... bundle exec ruby -W0 -I tmp/$(ruby -e 'print RUBY_VERSION') bench/ractors.rb
require "json"
require "nupur_json"

statuses = JSON.parse(File.read(File.join(ENV.fetch("CORPUS"), "twitter.json")))["statuses"]
lines = Ractor.make_shareable((statuses.map { |s| JSON.generate(s) } * 20).map(&:freeze))
WORKERS = Integer(ENV.fetch("WORKERS", "4"))

# Each reader by name: a Ractor runs it by name, as a Proc made here could
# not be shared.
def read(name, t)
  case name
  when "json parse" then o = JSON.parse(t); [o["id"], o.dig("user", "screen_name"), o["text"].size]
  when "nupur parse" then o = NupurJSON.parse(t); [o["id"], o.dig("user", "screen_name"), o["text"].size]
  when "nupur load" then d = NupurJSON.load(t); [d["id"], d.dig("user", "screen_name"), d["text"].size]
  end
end
READERS = ["json parse", "nupur parse", "nupur load"].freeze

def time
  t = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  yield
  Process.clock_gettime(Process::CLOCK_MONOTONIC) - t
end

def one(lines, reader) = lines.sum { read(reader, _1)[2] }

def spread(lines, reader, n)
  slices = lines.each_slice((lines.size + n - 1) / n).map { Ractor.make_shareable(_1) }
  rs = slices.map { |slice| Ractor.new(slice, reader) { |sl, rd| sl.sum { read(rd, _1)[2] } } }
  rs.sum { |r| r.respond_to?(:value) ? r.value : r.take }
end

puts "#{lines.size} documents, #{lines.sum(&:bytesize) / 1024} KiB, #{WORKERS} Ractors"
base = nil
READERS.each do |name|
  reader = name
  one(lines, reader); spread(lines, reader, WORKERS)
  t1 = Array.new(5) { time { one(lines, reader) } }.sort[2]
  tn = Array.new(5) { time { spread(lines, reader, WORKERS) } }.sort[2]
  base ||= t1
  puts format("%-12s  1 Ractor %7.1f ms (%.2fx)   %d Ractors %7.1f ms (%.2fx)", name, t1 * 1e3, base / t1, WORKERS, tn * 1e3, base / tn)
rescue Ractor::RemoteError, Ractor::IsolationError => e
  puts format("%-12s  %s", name, "#{e.class}: #{(e.cause || e).message[0, 80]}")
end
