require "json"; require "nupur_json"
def rate(sec)
  n = 0; t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC); t = t0
  while t - t0 < sec
    yield; n += 1; t = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  end
  n / (t - t0)
end
def med(rounds, base, cand) = Array.new(rounds) { a = rate(0.5, &base); b = rate(0.5, &cand); b / a }.sort[rounds / 2]
[["twitter", ["statuses"]], ["citm_catalog", ["performances"]]].each do |name, path|
  src = File.read(File.join(ENV["CORPUS"], "#{name}.json"))
  keys = JSON.parse(src).dig(*path).flat_map(&:keys).uniq.map(&:to_sym)
  st = Struct.new(*keys); da = Data.define(*keys)
  d = NupurJSON.load(src)
  check = d.__to_structs(path, st)
  raise "mismatch" unless check.map(&:to_h).zip(d.dig(*path)).all? { |s, h| h.all? { |k, v| s[k.to_sym] == v } }
  r = 5
  puts "#{name} (#{path.join('/')}: #{check.size} objects, #{keys.size} members)"
  puts "  build only, vs Hashes from the same document:  Struct=%.2f  Data=%.2f" %
       [med(r, -> { d.dig(*path) }, -> { d.__to_structs(path, st) }), med(r, -> { d.dig(*path) }, -> { d.__to_structs(path, da) })]
  json = -> { JSON.parse(src).dig(*path) }
  puts "  whole, vs JSON.parse(src).dig(path):  NupurJSON.parse=%.2f  load+dig(Hash)=%.2f  load+Struct=%.2f  load+Data=%.2f" %
       [med(r, json, -> { NupurJSON.parse(src).dig(*path) }), med(r, json, -> { NupurJSON.load(src).dig(*path) }),
        med(r, json, -> { NupurJSON.load(src).__to_structs(path, st) }), med(r, json, -> { NupurJSON.load(src).__to_structs(path, da) })]
end
