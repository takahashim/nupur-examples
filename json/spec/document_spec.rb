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

  it "tells arrays from objects and counts them" do
    d = NupurJSON.load('{"a":[1,2,3],"o":{"k":1}}')
    expect([d.object?, d.array?, d["a"].array?, d["o"].object?]).to eq([true, false, true, true])
    expect([d.size, d["a"].size, d["o"].size]).to eq([2, 3, 1])
    expect(d.keys).to eq(%w[a o])
    expect(d["a"].keys).to eq([])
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
