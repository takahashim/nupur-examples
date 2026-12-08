# frozen_string_literal: true

require_relative "spec_helper"

RSpec.describe "NupurJSON::Document.new" do
  it "makes the document load would make of generate's text" do
    rng = Random.new(31)
    2_000.times do
      v = RandomValue.value(rng)
      text = NupurJSON.generate(v)
      d = NupurJSON::Document.new(v)
      expect(d).to be_a(NupurJSON::Document)
      expect(d.to_ruby).to eq(NupurJSON.load(text).to_ruby)
      expect(d.to_json).to eq(text)
      expect(d.raw_json).to eq(text)
    end
  end

  it "gives every container its text, which to_json then copies" do
    v = { "a" => [1, 2.5, "q\"\n", 2**80, nil, true], "b" => { "c" => [], "é" => " " } }
    d = NupurJSON::Document.new(v)
    expect(d["a"].raw_json).to eq(JSON.generate(v["a"]))
    expect(d["b"].raw_json).to eq(JSON.generate(v["b"]))
    expect(d["b"]["c"].raw_json).to eq("[]")
    expect(d["a"].to_json).to eq(JSON.generate(v["a"]))
    expect(d.dig("a", 3)).to eq(2**80)
    expect(d.dig("a", 2)).to eq("q\"\n")
  end

  it "takes a String in any encoding generate takes, and refuses what it refuses" do
    expect(NupurJSON::Document.new(["é".encode("UTF-16LE")]).to_ruby).to eq(["é"])
    expect { NupurJSON::Document.new(["\xFF"]) }.to raise_error(NupurJSON::GeneratorError)
    expect { NupurJSON::Document.new([Float::NAN]) }.to raise_error(NupurJSON::GeneratorError)
    deep = (1..101).reduce([]) { |a, _| [a] }
    expect { NupurJSON::Document.new(deep) }.to raise_error(NupurJSON::NestingError)
  end

  it "parses what a to_json answers, and refuses it if it is not JSON" do
    spaced = Object.new
    def spaced.to_json(*) = '{ "x" : [1, 2] }'
    d = NupurJSON::Document.new({ "o" => spaced, "s" => :sym })
    expect(d.to_ruby).to eq({ "o" => { "x" => [1, 2] }, "s" => "sym" })
    expect(d.to_json).to eq('{"o":{"x":[1,2]},"s":"sym"}')
    expect(d["o"].raw_json).to eq('{ "x" : [1, 2] }')
    [["bare"], "[1,", "1 2", ""].each do |bad|
      o = Object.new
      o.define_singleton_method(:to_json) { |*| bad.is_a?(Array) ? bad[0] : bad }
      expect { NupurJSON::Document.new([o]) }.to raise_error(NupurJSON::GeneratorError), bad.inspect
    end
  end

  it "is a method of the class alone" do
    expect(NupurJSON::Document.singleton_methods(false)).to include(:new)
    expect(NupurJSON::Document.private_instance_methods(false)).not_to include(:new)
    expect { NupurJSON::Document.new }.to raise_error(ArgumentError)
  end

  it "is a scalar document when the value is a scalar" do
    expect(NupurJSON::Document.new(12).to_json).to eq("12")
    expect(NupurJSON::Document.new("s").raw_json).to eq('"s"')
    expect(NupurJSON::Document.new(nil).to_ruby).to be_nil
  end

  it "is shareable, and edits as a loaded document does" do
    d = NupurJSON::Document.new({ "a" => [1, { "b" => 2 }], "c" => { "d" => 3 } })
    expect(Ractor.shareable?(d)).to be(true)
    d2 = d.set(["a", 1, "b"], [3.5])
    expect(d2.to_json).to eq('{"a":[1,{"b":[3.5]}],"c":{"d":3}}')
    expect(d2["c"].raw_json).to eq('{"d":3}')
    expect { d2["a"].raw_json }.to raise_error(NupurJSON::JSONError)
  end
end
