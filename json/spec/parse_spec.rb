# frozen_string_literal: true

require_relative "spec_helper"

RSpec.describe "NupurJSON.parse" do
  def same(src, opts = {})
    expect(src).to answer_as_json_does(-> { JSON.parse(src, **opts) }, -> { NupurJSON.parse(src, **opts) })
  end

  it "parses the scalars, at the top level too" do
    %w[1 -0 0 -1 1.0 -0.0 1e2 1E+2 0e0 1.5e3 2e308 0.1e-400 true false null "a"].each { same(_1) }
    same("123456789012345678901234567890")
    same("-123456789012345678901234567890")
  end

  it "parses numbers to the same Float, bit for bit" do
    rng = Random.new(3)
    5_000.times do
      d = RandomValue.float(rng)
      text = JSON.generate(d)
      expect(NupurJSON.parse(text).to_s).to eq(JSON.parse(text).to_s)
      expect([NupurJSON.parse(text)].pack("D")).to eq([JSON.parse(text)].pack("D"))
    end
  end

  it "reads every shape of number to json's own answer, bit for bit" do
    rng = Random.new(8)
    digits = ->(n) { Array.new(n) { rng.rand(10) }.join }
    texts = Array.new(30_000) do
      int = rng.rand(4).zero? ? "0" : (rng.rand(1..9).to_s + digits.(rng.rand(0..22)))
      frac = rng.rand(2).zero? ? "" : ".#{("0" * rng.rand(0..8)) + digits.(rng.rand(1..22))}"
      exp = rng.rand(3).zero? ? "" : "#{%w[e E].sample(random: rng)}#{['', '+', '-'].sample(random: rng)}#{rng.rand(0..400)}"
      "#{rng.rand(2).zero? ? '-' : ''}#{int}#{frac}#{exp}"
    end
    texts += %w[1e400 -1e400 1e-400 4.9e-324 2.4703282292062327e-324 2.4703282292062328e-324
                1.7976931348623157e308 1.7976931348623159e308 9007199254740993 0.1e1 123456789012345678
                1234567890123456789 12345678901234567890 99999999999999999999 1e99999999999999999999
                1e-99999999999999999999]
    texts.each do |t|
      j = JSON.parse(t)
      n = NupurJSON.parse(t)
      expect([n.class, n.is_a?(Float) ? [n].pack("D") : n]).to eq([j.class, j.is_a?(Float) ? [j].pack("D") : j]), t
    end
  end

  it "reads a fraction under a 19-digit negative exponent as zero, where json wraps to Infinity" do
    %w[0.12e-9223372036854775807 -1.25e-9223372036854775807 0.12e-9223372036854775806].each do |t|
      zero = t.start_with?("-") ? -0.0 : 0.0
      expect([NupurJSON.parse(t)].pack("D")).to eq([zero].pack("D")), t
      expect([NupurJSON.load("[#{t}]").to_ruby[0]].pack("D")).to eq([zero].pack("D")), t
    end
  end

  it "refuses what json refuses in a number" do
    %w[01 -01 1. .5 - -a 1e 1e+ +1 NaN Infinity -Infinity].each { same(_1) }
  end

  it "takes NaN and the infinities under allow_nan" do
    %w[NaN Infinity -Infinity [-Infinity] [-NaN]].each { same(_1, allow_nan: true) }
  end

  it "decodes escapes as json does, a surrogate only in a pair" do
    ['"\\/\\b\\f\\n\\r\\t\\"\\\\"', '"\\u00e9"', '"\\uD83D\\uDE00"', '"\\u0000"',
     '"\\ud800"', '"\\udc00\\ud800"', '"\\ud800x"', '"\\u12"', '"\\x"'].each { same(_1) }
    ['"\\x\\q"', '"\\u12"'].each { same(_1, allow_invalid_escape: true) }
  end

  it "refuses a raw control character unless allow_control_characters" do
    same("\"a\tb\"")
    same("\"a\u0001\"")
    same("\"a\tb\u0001\"", allow_control_characters: true)
  end

  it "refuses what json refuses in the structure" do
    ["", "  ", "[1] x", "[1,]", "[,]", "{\"a\" 1}", "{\"a\":1,}", "{1:2}", "[1 2]", "tru", "nul", "[",
     "{", "\"abc", "\xEF\xBB\xBF[1]", " [1]", "\f[1]", "[1]\n", " [1] "].each { same(_1) }
  end

  it "takes trailing commas and comments under their options" do
    ["[1,]", "{\"a\":1,}", "[,]", "[1,,]"].each { same(_1, allow_trailing_comma: true) }
    ["// c\n[1, /* x */ 2] // e", "[1 /* x", "[1] /", "#[1]"].each { same(_1, allow_comments: true) }
  end

  it "refuses a duplicate key unless allow_duplicate_key, then keeps the last" do
    same('{"a":1,"a":2}')
    same('{"a":1,"a":2}', allow_duplicate_key: true)
  end

  it "fills long Arrays and Hashes across its batches of sixteen as json does" do
    [0, 1, 15, 16, 17, 31, 32, 33, 100].each do |n|
      same(JSON.generate(Array.new(n) { |i| [i, "s#{i}", i * 0.5] }))
      same(JSON.generate(Array.new(n) { |i| ["k#{i}", { "v" => i }] }.to_h))
    end
  end

  it "fills containers past the value stack's room, deep and wide at once" do
    # Each level holds 40 values before its child, so 2048 slots run out
    # past the fiftieth level and the rest go in one call per value.
    [10, 60, 99].each do |depth|
      arr = (1..depth).reduce([:leaf]) { |inner, d| Array.new(40) { |i| i * d } + [inner] }
      same(JSON.generate(arr))
      hash = (1..depth).reduce({ "leaf" => 1 }) { |inner, d| Array.new(40) { |i| ["k#{i}", d] }.to_h.merge("child" => inner) }
      same(JSON.generate(hash))
      dup = (1..depth).reduce('{"leaf":1,"leaf":2}') { |inner, d| "{" + Array.new(40) { |i| "\"k#{i}\":#{d}" }.join(",") + ",\"child\":#{inner}}" }
      same(dup)
      same(dup, allow_duplicate_key: true)
    end
  end

  it "finds a duplicate key in any batch, and names it, as json does" do
    keys = Array.new(40) { |i| "k#{i}" }
    [[0, 1], [2, 17], [15, 16], [16, 33], [5, 39], [0, 39]].each do |a, b|
      dup = keys.dup
      dup[b] = dup[a]
      src = "{" + dup.each_with_index.map { |k, i| "\"#{k}\":#{i}" }.join(",") + "}"
      same(src)
      same(src, allow_duplicate_key: true)
      same("[1,#{src}]", symbolize_names: true)
      expect { NupurJSON.parse(src) }.to raise_error(NupurJSON::ParserError, /duplicate key "k#{a}"/)
    end
  end

  it "counts nesting as json does" do
    %w[[[]] [{}] {"a":[]} [[[]]] {"a":{"b":1}} [1]].each { same(_1, max_nesting: 1) }
    same("[" * 100 + "]" * 100)
    same("[" * 101 + "]" * 101)
    same("[" * 300 + "]" * 300, max_nesting: 0)
  end

  it "reads a nesting of some hundreds on a Fiber's stack and a Thread's, as on the main one" do
    # A frame a level is a few hundred bytes: a Fiber's stack ran out near
    # 150 levels while an Error, and every Result of one, was 280 bytes.
    src = '{"a":[' * 250 + "1" + "]}" * 250
    want = JSON.parse(src, max_nesting: 0)
    expect(NupurJSON.parse(src, max_nesting: 0)).to eq(want)
    expect(Fiber.new { NupurJSON.parse(src, max_nesting: 0) }.resume).to eq(want)
    expect(Thread.new { NupurJSON.parse(src, max_nesting: 0) }.value).to eq(want)
  end

  it "refuses nesting past the native stack's room rather than overflowing it" do
    expect { NupurJSON.parse("[" * 1_000_000 + "]" * 1_000_000, max_nesting: 0) }
      .to raise_error(NupurJSON::NestingError)
  end

  it "symbolizes names and freezes as json does" do
    same('{"a":{"b":[1,"x"]}}', symbolize_names: true)
    v = NupurJSON.parse('{"a":["x",{"b":"y"}]}', freeze: true)
    expect(v).to eq(JSON.parse('{"a":["x",{"b":"y"}]}', freeze: true))
    expect([v, v["a"], v["a"][0], v["a"][1], v["a"][1]["b"]]).to all(be_frozen)
    expect(NupurJSON.parse('{"k":1}').keys.first).to be_frozen
    expect(NupurJSON.parse('["x"]').first).not_to be_frozen
  end

  it "reads the source in its own encoding, transcoding as json does" do
    same('"abc"'.encode("UTF-16LE"))
    same("\"\xE9\"".dup.force_encoding("ISO-8859-1"))
    same("[\"\xC3\xA9\"]".b)
  end

  it "refuses text that is not UTF-8, where json passes the bytes through" do
    expect(JSON.parse("[\"\xFF\"]")).to eq(["\xFF"])
    expect { NupurJSON.parse("[\"\xFF\"]") }.to raise_error(NupurJSON::ParserError, /UTF-8/)
  end

  it "round-trips json's own output for random documents" do
    rng = Random.new(4)
    2_000.times do
      text = JSON.generate(RandomValue.value(rng))
      same(text)
      same(text, symbolize_names: true)
    end
  end

  it "converts nothing: the source must be a String" do
    expect { NupurJSON.parse(:sym) }.to raise_error(TypeError)
    expect { NupurJSON.parse(nil) }.to raise_error(TypeError)
    expect { NupurJSON.parse("[1]", bogus: 1) }.to raise_error(ArgumentError, /unknown keyword: bogus/)
    expect { NupurJSON.parse("[1]", decimal_class: Float) }.to raise_error(ArgumentError, /decimal_class/)
  end

  it "leaves the source unlocked, after a parse and after an error alike" do
    src = +'{"a":[1,2]}'
    NupurJSON.parse(src)
    expect { src << " " }.not_to raise_error
    bad = +"[1,"
    expect { NupurJSON.parse(bad) }.to raise_error(NupurJSON::ParserError)
    expect { bad << "2]" }.not_to raise_error
    expect(NupurJSON.parse(bad)).to eq([1, 2])
  end

  it "trusts Ruby's coderange for the source, and refuses one Ruby finds broken" do
    good = +'["\u00e9", "é"]'
    expect(NupurJSON.parse(good)).to eq(%w[é é])
    expect(good.valid_encoding?).to be(true)
    broken = +"[\"\xFF\"]"
    expect { NupurJSON.parse(broken) }.to raise_error(NupurJSON::ParserError, /UTF-8/)
  end

  it "has json's exception hierarchy" do
    expect(NupurJSON::NestingError.ancestors).to include(NupurJSON::ParserError, NupurJSON::JSONError, StandardError)
    expect(NupurJSON::GeneratorError.ancestors).to include(NupurJSON::JSONError)
    expect(NupurJSON::InternalError.ancestors).not_to include(StandardError)
  end
end
