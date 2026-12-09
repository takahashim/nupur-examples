# frozen_string_literal: true

require_relative "spec_helper"

RSpec.describe "NupurJSON.generate" do
  def same(obj, opts = nil, method: :generate)
    expect(obj).to answer_as_json_does(-> { JSON.public_send(method, obj, opts) },
                                       -> { NupurJSON.public_send(method, obj, opts) })
  end

  # Strict: the native kinds only, so no Ruby of the caller's runs.
  def strict(obj, opts = {}, method: :generate)
    same(obj, { strict: true }.merge(opts), method: method)
  end

  it "writes the scalars as json does" do
    [nil, true, false, 0, -1, 2**62, 2**64, -(2**100), 10**40].each { strict(_1) }
  end

  it "writes Floats byte for byte as json does (Grisu2)" do
    [0.0, -0.0, 0.1, 1.0, 100.0, 1e15, 1e16, 1e20, 2.5e-5, 1e-6, 1e-7, 5e-324, 1.5e300, Float::MAX, -1.0 / 3].each { strict(_1) }
    rng = Random.new(1)
    20_000.times { strict(RandomValue.float(rng)) }
  end

  it "refuses NaN and the infinities unless allow_nan, then writes them as json does" do
    [Float::NAN, Float::INFINITY, -Float::INFINITY].each do |d|
      strict(d)
      strict([d], { allow_nan: true })
    end
  end

  it "escapes Strings as json does, under each escaping mode" do
    s = "\u0000\u001f\u007f\b\f\n\r\t\"\\/ é 😀    </script>"
    [{}, { script_safe: true }, { ascii_only: true }, { ascii_only: true, script_safe: true }].each do |o|
      strict(s, o)
      strict({ s => s }, o)
    end
  end

  it "reads a String's encoding as json does" do
    strict("abc".b)
    strict("\xC3\xA9".b)
    strict("\xFF".b)
    strict("\xFF".dup.force_encoding("UTF-8"))
    strict("\xE9".dup.force_encoding("ISO-8859-1"))
    strict("é".encode("UTF-16LE"))
    strict("\x82".dup.force_encoding("Shift_JIS"))
    strict("ab".encode("US-ASCII"))
  end

  it "lays containers out as json does, under every layout option" do
    obj = { "a" => [1, {}, [], { "b" => nil }], "c" => {}, d: [[]] }
    strict(obj)
    strict(obj, method: :pretty_generate)
    strict(obj, { indent: "\t", space: " ", space_before: " ", object_nl: "\n", array_nl: "\n" })
    strict(obj, { indent: "  ", array_nl: "\n" })
    strict(obj, { object_nl: "\n" })
    strict([1, [2]], { indent: "  ", array_nl: "\n", depth: 2 })
    strict(obj, { indent: "" })
  end

  it "keeps json's nesting limit, and its message's class" do
    deep = [[[1]]]
    strict(deep, { max_nesting: 3 })
    strict(deep, { max_nesting: 2 })
    strict(Array.new(100) { [] }.reduce { |a, b| [a] })
    strict(eval("[" * 101 + "]" * 101)) # rubocop:disable Security/Eval
    strict(eval("[" * 300 + "]" * 300), { max_nesting: 0 }) # rubocop:disable Security/Eval
  end

  it "stops a cycle with max_nesting: 0 instead of overflowing the stack" do
    a = []
    a << a
    expect { NupurJSON.generate(a, max_nesting: 0, strict: true) }.to raise_error(NupurJSON::NestingError)
  end

  it "counts a depth: at the top of the range one deeper without wrapping" do
    top = 2**64 - 1
    expect { NupurJSON.generate([1], depth: top) }
      .to raise_error(NupurJSON::NestingError, /nesting of #{top} /)
    expect { NupurJSON.generate([1], depth: top, max_nesting: 0) }
      .to raise_error(NupurJSON::NestingError, /nesting of #{top} /)
  end

  it "refuses in strict mode what json refuses" do
    strict(Object.new)
    strict(1r)
    strict(Class.new(Hash).new)
    strict([Class.new(String).new("x")])
    strict({ 1 => 2 })
    s = +"s"
    def s.to_json(*) = '"S"'
    strict([s])
  end

  it "writes Symbols as Strings in strict mode, as values and keys" do
    strict([:a, { b: :c }])
  end

  it "refuses a Hash whose String and Symbol keys spell one name, as json does" do
    strict({ "a" => 1, a: 2 })
    strict({ "a" => 1, b: 2 })
    strict({ "a" => 1, a: 2 }, { allow_duplicate_key: true })
  end

  it "matches json over random documents, in every layout and escaping" do
    rng = Random.new(2)
    opts = [{}, { script_safe: true }, { ascii_only: true }, { indent: "  ", space: " ", object_nl: "\n", array_nl: "\n" }]
    3_000.times do
      v = RandomValue.value(rng)
      strict(v, opts.sample(random: rng))
    end
  end

  describe "its options" do
    it "refuses an unknown one, and one of json's it does not take, as ArgumentError" do
      expect { NupurJSON.generate(1, bogus: 1) }.to raise_error(ArgumentError, /unknown keyword: bogus/)
      expect { NupurJSON.generate(1, as_json: ->(x) { x }) }.to raise_error(ArgumentError, /as_json/)
      expect { NupurJSON.generate(1, sort_keys: true) }.to raise_error(ArgumentError, /sort_keys/)
    end

    it "converts nothing: a layout option must be a String, a count an Integer" do
      expect { NupurJSON.generate([1], indent: 1) }.to raise_error(TypeError)
      expect { NupurJSON.generate([1], max_nesting: "3") }.to raise_error(TypeError)
      expect { NupurJSON.generate([1], "x") }.to raise_error(TypeError)
      expect { NupurJSON.generate([1], depth: -1) }.to raise_error(ArgumentError)
    end
  end

  it "answers a UTF-8 String" do
    expect(NupurJSON.generate(["é"]).encoding).to eq(Encoding::UTF_8)
  end

  describe "a to_json that is handed the state" do
    # Nested through the state, as ActiveSupport's and most models' are:
    # the state carries the depth, so one document keeps its indentation.
    let(:node) do
      Class.new do
        def initialize(kids) = @kids = kids
        def to_json(state = nil, *) = { "kids" => @kids }.to_json(state)
      end
    end

    it "keeps each node's own depth over one shared state" do
      tree = [node.new([node.new([]), node.new([node.new([])])]), node.new([])]
      opts = { indent: "  ", space: " ", object_nl: "\n", array_nl: "\n" }
      expect(NupurJSON.generate(tree, **opts)).to eq(JSON.generate(tree, **opts))
      expect(NupurJSON.generate(tree)).to eq(JSON.generate(tree))
    end

    it "gives a to_json the depth even when an earlier one left the state's depth changed" do
      left = Class.new { def to_json(state = nil, *) = (state.depth = 7; "1") }
      keeps = Class.new { def to_json(state = nil, *) = state.depth.to_s }
      doc = [left.new, [keeps.new], keeps.new]
      expect(NupurJSON.generate(doc)).to eq(JSON.generate(doc))
    end
  end
end
