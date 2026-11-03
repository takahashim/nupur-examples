# frozen_string_literal: true

require_relative "spec_helper"

RSpec.describe "NupurJSON.load" do
  let(:corpus) { ENV.fetch("CORPUS", nil) }

  it "reads back, whole, what json parses" do
    rng = Random.new(10)
    2_000.times do
      text = JSON.generate(RandomValue.value(rng))
      expect(NupurJSON.load(text).to_ruby).to eq(JSON.parse(text))
    end
  end

  it "answers a scalar where a path ends at one, and a Node where it ends at a container" do
    d = NupurJSON.load('{"a":[1,2.5,"x",null,true,{"b":"é\\n"}],"c":{}}')
    expect(d["a"]).to be_a(NupurJSON::Node)
    expect(d["a"][0]).to eq(1)
    expect(d["a"][1]).to eq(2.5)
    expect(d["a"][-1]["b"]).to eq("é\n")
    expect(d.dig("a", 5, "b")).to eq("é\n")
    expect(d.dig(:a, 2)).to eq("x")
    expect(d["a"][3]).to be_nil
    expect(d["a"][4]).to be(true)
    expect(d["missing"]).to be_nil
    expect(d.dig("a", 99, "b")).to be_nil
    expect(d.dig("a", 0, "b")).to be_nil
    expect(d["c"].to_ruby).to eq({})
  end

  # A String Ruby has not scanned yet (as File.binread makes) is checked by
  # the extension, not by Ruby's scan; held or released, the answer is one.
  it "reads UTF-8 that Ruby has not scanned, and refuses what is not UTF-8" do
    text = '{"k":"日本語","é":[1]}'
    [false, true].each do |gvl|
      fresh = text.b.force_encoding(Encoding::UTF_8)
      expect(NupurJSON.load(fresh, gvl: gvl).to_ruby).to eq(JSON.parse(text))
      expect(NupurJSON.load(text.b, gvl: gvl).to_ruby).to eq(JSON.parse(text))
      ["[\"\xFF\"]", "[\"\xE6\x97\"]", "[\"\xED\xA0\x80\"]"].each do |bad|
        [bad.b, bad.b.force_encoding(Encoding::UTF_8)].each do |src|
          expect { NupurJSON.load(src, gvl: gvl) }
            .to raise_error(NupurJSON::ParserError, /valid UTF-8/)
        end
      end
    end
    expect { NupurJSON.load(text.encode(Encoding::UTF_16LE)) }.to raise_error(NupurJSON::ParserError)
  end

  it "tells arrays from objects and counts them" do
    d = NupurJSON.load('{"a":[1,2,3],"o":{"k":1}}')
    expect([d.object?, d.array?, d["a"].array?, d["o"].object?]).to eq([true, false, true, true])
    expect([d.size, d["a"].size, d["o"].size]).to eq([2, 3, 1])
    expect(d.keys).to eq(%w[a o])
    expect(d["a"].keys).to eq([])
  end

  it "answers an Enumerator from each without a block" do
    d = NupurJSON.load('{"a":[1,2],"b":3}')
    e = d.each
    expect(e).to be_a(Enumerator)
    expect(e.next.first).to eq("a")
    expect(d["a"].each.to_a).to eq([1, 2])
    expect(d["a"].each_with_index.to_a).to eq([[1, 0], [2, 1]])
  end

  it "is Enumerable over elements and pairs" do
    d = NupurJSON.load('{"a":[1,{"x":2}],"b":"s"}')
    expect(d["a"].map { |v| v.is_a?(NupurJSON::Node) ? v.to_ruby : v }).to eq([1, { "x" => 2 }])
    expect(d.map { |k, v| [k, v.is_a?(NupurJSON::Node) ? v.to_ruby : v] }).to eq([["a", [1, { "x" => 2 }]], %w[b s]])
    expect(d.to_a.size).to eq(2)
  end

  it "writes a place back as json would write its value" do
    rng = Random.new(11)
    1_000.times do
      v = RandomValue.value(rng)
      text = JSON.generate(v)
      d = NupurJSON.load(text)
      expect(d.to_json).to eq(JSON.generate(JSON.parse(text)))
    end
    d = NupurJSON.load('{"a" : [ 1 , "q\\"x" , {"z": 1e3} ]}')
    expect(d["a"].to_json).to eq('[1,"q\\"x",{"z":1000.0}]')
  end

  it "writes a large place in parallel runs to the same text as json" do
    rng = Random.new(12)
    row = ->(i) { { "i" => i, "f" => i * 0.25, "s" => "v\"#{i}", "a" => [i, nil, true] } }
    shapes = [
      Array.new(20_000) { |i| row.(i) },                                  # an array, split at the top
      Array.new(20_000) { |i| ["k#{i}", row.(i)] }.to_h,                   # an object's pairs
      { "meta" => { "n" => 1 }, "rows" => Array.new(20_000) { |i| row.(i) }, "end" => [1, 2] }, # down the heavy child
      [[{ "deep" => Array.new(30_000) { |i| [i, "x"] } }], "tail"],       # down two more
      [Array.new(30_000) { |i| i }, Array.new(30_000) { |i| i }],          # no child holds half
      [Array.new(70_000) { |i| i }],                                     # a heavy child of scalars
      Array.new(3) { Array.new(30_000) { rng.rand } }                      # too few children to share
    ]
    shapes.each do |v|
      text = JSON.generate(v)
      d = NupurJSON.load(text)
      expect(d.to_json).to eq(text)
      expect(NupurJSON.load(JSON.pretty_generate(v)).to_json).to eq(text)
    end
    big = NupurJSON.load(JSON.generate(shapes[2]))
    expect(big["rows"].to_json).to eq(JSON.generate(shapes[2]["rows"]))
  end

  it "writes the deepest document it loads, on a small Fiber and across threads" do
    deep = "[" * 9_990 + "1" + "]" * 9_990
    wide = "[#{Array.new(20_000) { |i| i.even? ? deep : '{"a":{}}' }.join(',')}]"
    [deep, "{\"k\":#{deep}}", wide, "[[{}],[],{},#{deep}]"].each do |text|
      d = NupurJSON.load(text)
      expect(d.to_json).to eq(text)
      expect(Fiber.new { d.to_json }.resume).to eq(text)
    end
  end

  it "copies canonical text whole, and the copy is json's own text" do
    rng = Random.new(13)
    plain = lambda do |depth|
      case depth.zero? ? rng.rand(4) : rng.rand(6)
      when 0 then rng.rand(-10**25..10**25)
      when 1 then ["", "a", "é😀", "x/y", " "].sample(random: rng)
      when 2 then [true, false, nil].sample(random: rng)
      when 3 then rng.rand(-1000..1000)
      when 4 then Array.new(rng.rand(4)) { plain.(depth - 1) }
      else Array.new(rng.rand(4)) { |i| ["k#{i}", plain.(depth - 1)] }.to_h
      end
    end
    2_000.times do
      v = [plain.(4), { "f" => 1.5, "e" => "a\nb", "z" => -0, "p" => [plain.(3)] }, plain.(3)]
      text = JSON.generate(v)
      expect(NupurJSON.load(text).to_json).to eq(text)
      expect(NupurJSON.load(JSON.pretty_generate(v)).to_json).to eq(text)
      expect(NupurJSON.load(text)[1]["p"].to_json).to eq(JSON.generate(v[1]["p"]))
    end
    # Text that parses to what json writes otherwise is never copied.
    ['[-0]', '[1.0]', '[1e2]', '["\\u0041"]', '["\\/"]', '[ 1]', "{\"a\":[1,\n2]}"].each do |src|
      expect(NupurJSON.load(src).to_json).to eq(JSON.generate(JSON.parse(src))), src
    end
    # Canonical runs beside a float, across threads.
    rows = Array.new(20_000) { |i| i.zero? ? [0.5] : [i, "s#{i}", { "k" => [i] }] }
    expect(NupurJSON.load(JSON.generate(rows)).to_json).to eq(JSON.generate(rows))
  end

  it "answers a place's text as given, by raw_json" do
    src = " \n{\"a\" : [ 1.0, \"\\u0041\", -0 ],\n \"b\":{\"c\":{}}, \"n\": 1e2 } \t"
    d = NupurJSON.load(src)
    expect(d.raw_json).to eq(src.strip)
    expect(d["a"].raw_json).to eq('[ 1.0, "\\u0041", -0 ]')
    expect(d["b"].raw_json).to eq('{"c":{}}')
    expect(d["b"]["c"].raw_json).to eq("{}")
    expect(d.raw_json.encoding).to eq(Encoding::UTF_8)
    expect(NupurJSON.load(" 12.50 ").raw_json).to eq("12.50")
    expect(NupurJSON.load('"\\u00e9"').raw_json).to eq('"\\u00e9"')
    rng = Random.new(14)
    200.times do
      v = RandomValue.value(rng)
      text = JSON.pretty_generate([v])
      expect(NupurJSON.load(text).raw_json).to eq(text)
      expect(JSON.parse(NupurJSON.load(text)[0].raw_json)).to eq(JSON.parse(text)[0]) if v.is_a?(Array) || v.is_a?(Hash)
    end
  end

  it "keeps the document alive while a Node is held" do
    node = NupurJSON.load('{"a":{"b":[1,2,3]}}')["a"]["b"]
    GC.start(full_mark: true, immediate_sweep: true)
    GC.compact if GC.respond_to?(:compact)
    expect(node.to_ruby).to eq([1, 2, 3])
  end

  it "is not changed by changes to its source" do
    src = +'{"k":"value"}'
    d = NupurJSON.load(src)
    src.replace('{"k":"other"}')
    expect(d["k"]).to eq("value")
  end

  it "refuses what json refuses" do
    ["", "[1,", "{\"a\" 1}", "[1] x", "nul", "\"\\x\"", "\"\\ud800\"", "[01]"].each do |bad|
      expect { NupurJSON.load(bad) }.to raise_error(NupurJSON::ParserError), bad.inspect
      expect { JSON.parse(bad) }.to raise_error(JSON::ParserError), bad.inspect
    end
    expect { NupurJSON.load("[\"\xFF\"]") }.to raise_error(NupurJSON::ParserError)
  end

  it "refuses an unknown keyword" do
    expect { NupurJSON.load("[1]", gv1: false) }.to raise_error(ArgumentError, "unknown keyword: :gv1")
  end

  it "stops a long load or to_json with the GVL released when a Timeout interrupts it" do
    require "timeout"
    big = "[" + Array.new(4_000_000) { |i| i }.join(",") + "]"
    t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    NupurJSON.load(big, gvl: false)
    whole = Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0
    t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    expect { Timeout.timeout(whole / 20) { NupurJSON.load(big, gvl: false) } }.to raise_error(Timeout::Error)
    expect(Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0).to be < whole * 0.8
    # Spaced, so to_json writes it (with the GVL released) rather than
    # copying canonical text.
    d = NupurJSON.load(big.gsub(",", ", "))
    expect { Timeout.timeout(0.0005) { 20.times { d.to_json } } }.to raise_error(Timeout::Error)
    expect(d.to_json).to eq(big)
  end

  it "parses with or without the GVL, to the same tape" do
    text = JSON.generate(Array.new(20_000) { |i| { "i" => i, "s" => "v#{i}" } })
    expect(NupurJSON.load(text, gvl: false).to_ruby).to eq(NupurJSON.load(text, gvl: true).to_ruby)
  end

  it "matches json on the benchmark corpora, when they are at hand" do
    skip "set CORPUS to json's benchmark data" unless corpus
    Dir[File.join(corpus, "*.json")].each do |f|
      src = File.read(f)
      expect(NupurJSON.load(src).to_ruby).to eq(JSON.parse(src)), f
      expect(NupurJSON.load(src).to_json).to eq(JSON.generate(JSON.parse(src))), f
    end
  end
end

RSpec.describe "a NupurJSON document between Ractors" do
  it "is shareable as made, and so is a Node of it" do
    d = NupurJSON.load('{"a":[1,{"b":"x"}]}')
    expect(Ractor.shareable?(d)).to be(true)
    expect(Ractor.shareable?(d["a"])).to be(true)
    expect(d).to be_frozen
  end

  it "is read from several Ractors at once, with no copy" do
    skip "no Ractor" unless defined?(Ractor)
    text = JSON.generate(Array.new(1_000) { |i| { "i" => i, "s" => "v#{i}" } })
    d = NupurJSON.load(text)
    rs = 4.times.map do |k|
      Ractor.new(d, k) do |doc, n|
        [doc.object_id, doc.dig(n * 100, "s"), doc[n].to_ruby, doc.size]
      end
    end
    out = rs.map { |r| r.respond_to?(:value) ? r.value : r.take }
    out.each_with_index do |(oid, s, h, size), n|
      expect([oid, s, h, size]).to eq([d.object_id, "v#{n * 100}", { "i" => n, "s" => "v#{n}" }, 1_000])
    end
  end

  it "can be loaded in one Ractor and read in another" do
    skip "no Ractor" unless defined?(Ractor)
    r = Ractor.new { NupurJSON.load('{"k":[1,2,3]}') }
    d = r.respond_to?(:value) ? r.value : r.take
    expect(d["k"].to_ruby).to eq([1, 2, 3])
  end
end
