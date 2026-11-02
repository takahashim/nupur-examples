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

  it "has json's exception hierarchy" do
    expect(NupurJSON::NestingError.ancestors).to include(NupurJSON::ParserError, NupurJSON::JSONError, StandardError)
    expect(NupurJSON::GeneratorError.ancestors).to include(NupurJSON::JSONError)
    expect(NupurJSON::InternalError.ancestors).not_to include(StandardError)
  end
end
