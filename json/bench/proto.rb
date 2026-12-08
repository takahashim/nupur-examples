require "json"; require "nupur_json"
def rate(sec)
  n = 0; t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC); t = t0
  while t - t0 < sec
    yield; n += 1; t = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  end
  n / (t - t0)
end
# Three leaf paths, chosen at random but fixed per corpus.
def leaf_paths(obj, rng, n = 3)
  Array.new(n) do
    path = []; v = obj
    loop do
      case v
      when Hash then break if v.empty?; k = v.keys.sample(random: rng); path << k; v = v[k]
      when Array then break if v.empty?; i = rng.rand(v.size); path << i; v = v[i]
      else break
      end
    end
    path
  end
end
rounds = Integer(ENV.fetch("ROUNDS", "5"))
puts "%-13s %8s %8s %8s %8s %8s %8s" % %w[corpus parse load load_nogvl load+dig to_ruby json_us]
ENV.fetch("CORPORA", "twitter citm_catalog canada ohai activitypub longtext").split.each do |name|
  src = File.read(File.join(ENV["CORPUS"], "#{name}.json"))
  paths = leaf_paths(JSON.parse(src), Random.new(1))
  json = -> { o = JSON.parse(src); paths.each { |p| o.dig(*p) } }
  cands = {
    "parse" => -> { NupurJSON.parse(src) },
    "load" => -> { NupurJSON.load(src) },
    "load_nogvl" => -> { NupurJSON.load(src, gvl: false) },
    "load+dig" => -> { d = NupurJSON.load(src); paths.each { |p| d.dig(*p) } },
    "to_ruby" => -> { NupurJSON.load(src).to_ruby },
  }
  json.call; cands.each_value(&:call)
  jrate = nil
  med = cands.transform_values do |c|
    rs = Array.new(rounds) { a = rate(0.5, &json); b = rate(0.5, &c); jrate = a; b / a }.sort
    rs[rounds / 2]
  end
  puts "%-13s %8.2f %8.2f %8.2f %8.2f %8.2f %8.0f" % [name, *med.values, 1e6 / jrate]
end
