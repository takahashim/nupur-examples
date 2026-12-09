# frozen_string_literal: true

require_relative "spec_helper"

# Outside strict mode: what has no native form is handed to its own
# `to_json(state)`, or written as its `to_s`, as the json gem does.
RSpec.describe "NupurJSON.generate outside strict mode" do
  def same(obj, opts = nil, method: :generate)
    expect(obj).to answer_as_json_does(-> { JSON.public_send(method, obj, opts) },
                                       -> { NupurJSON.public_send(method, obj, opts) })
  end

  let(:point) do
    Struct.new(:x, :y) do
      def to_json(*a) = { "x" => x, "y" => y }.to_json(*a)
    end
  end

  it "calls a to_json that hands its state on, keeping the depth for pretty output" do
    p = point.new(1, [2, 3])
    same([p, { "nested" => [p] }])
    same([p, { "nested" => [p] }], method: :pretty_generate)
    same({ "a" => [p] }, { indent: "\t", object_nl: "\n", array_nl: "\n", space: " " })
  end

  it "writes an object with json's Object#to_json as its to_s, as json does" do
    o = Object.new
    def o.to_s = "custom"
    same([o, :sym, 1r, Time.at(0).utc])
    same({ sym: :val })
  end

  it "writes a key again as it is now, when a to_json changed it" do
    key = +"k"
    grow = Object.new
    grow.define_singleton_method(:to_json) { |*| key << "!"; "1" }
    h = {}.compare_by_identity
    h[key] = grow
    expect(NupurJSON.generate([h, h, { k: 1 }, { k: 2 }])).to eq('[{"k":1},{"k!":1},{"k":1},{"k":2}]')
  end

  it "takes a subclass's or a singleton's own to_json, as json does" do
    s = +"s"
    def s.to_json(*) = '"S"'
    sub = Class.new(Hash) { def to_json(*) = '"H"' }
    same([s, sub.new])
    same([Class.new(String).new("x"), Class.new(Array).new([1])])
  end

  it "skips a private to_json for to_s, as json does" do
    k = Class.new do
      private def to_json(*) = '"priv"'
      def to_s = "tos"
    end
    same([k.new])
  end

  it "reads a key that is not a String or Symbol through its to_s, as json does" do
    same({ 1 => 2, nil => 3, 1.5 => 4 })
    same({ Class.new(String).new("k") => 1 })
  end

  it "refuses a to_json that answers no String, with json's TypeError" do
    y = Class.new { def to_json(*) = 5 }
    same([y.new])
  end

  it "passes a to_json's raise and throw through" do
    boom = Class.new { def to_json(*) = raise(IOError, "boom") }
    expect { NupurJSON.generate([boom.new]) }.to raise_error(IOError, "boom")
    toss = Class.new { def to_json(*) = throw(:out, :thrown) }
    expect(catch(:out) { NupurJSON.generate([toss.new]) }).to eq(:thrown)
  end

  it "may be called again from inside a to_json" do
    inner = Class.new { def to_json(*) = NupurJSON.generate({ "inner" => [1] }) }
    expect(NupurJSON.generate([inner.new])).to eq('[{"inner":[1]}]')
  end

  it "meets a to_json that adds a key to the Hash being written as json does" do
    h = { "a" => nil }
    grow = Class.new { define_method(:to_json) { |*| h["b"] = 1; "0" } }
    h["a"] = grow.new
    expect { JSON.generate(h) }.to raise_error(RuntimeError, /during iteration/)
    expect { NupurJSON.generate(h) }.to raise_error(RuntimeError, /during iteration/)
  end

  it "survives a to_json that deletes from or clears the Hash being written" do
    h = { "a" => nil, "b" => 2, "c" => 3 }
    h["a"] = Class.new { define_method(:to_json) { |*| h.delete("b"); h.clear; "0" } }.new
    expect(NupurJSON.generate(h)).to eq(JSON.generate(h.merge("a" => nil, "b" => 2, "c" => 3).tap { |x|
      x["a"] = Class.new { define_method(:to_json) { |*| x.delete("b"); x.clear; "0" } }.new
    }))
  end

  it "reads an Array's length again at each step, as json does" do
    a = [nil, 2]
    shrink = Class.new { define_method(:to_json) { |*| a.pop; "0" } }
    a[0] = shrink.new
    b = a.dup
    b[0] = Class.new { define_method(:to_json) { |*| b.pop; "0" } }.new
    expect(NupurJSON.generate(a)).to eq(JSON.generate(b))
  end

  it "asks an Array of Hashes again at each Hash, a to_json in one changing those after it" do
    make = lambda do
      a = [{ "x" => nil }, { "y" => 1 }, { "z" => 2 }, { "w" => 3 }]
      a[0]["x"] = Class.new { define_method(:to_json) { |*| a.delete_at(2); a[1] = { "n" => 9 }; a << [5]; "0" } }.new
      a
    end
    expect(NupurJSON.generate(make.call)).to eq(JSON.generate(make.call))
    clear = lambda do
      a = [{ "x" => nil }, { "y" => 1 }, { "z" => 2 }]
      a[0]["x"] = Class.new { define_method(:to_json) { |*| a.clear; "0" } }.new
      a
    end
    expect(NupurJSON.generate(clear.call)).to eq(JSON.generate(clear.call))
  end

  it "stops a cycle through to_json at max_nesting, by the depth it hands on" do
    # The cycle runs through json's own Array#to_json, so json's generator is
    # the one that meets the limit: the depth in the state it was handed
    # brought it there.
    c = Class.new { def to_json(*a) = [self].to_json(*a) }
    expect { JSON.generate([c.new]) }.to raise_error(JSON::NestingError, /nesting of 101/)
    expect { NupurJSON.generate([c.new]) }.to raise_error(JSON::NestingError, /nesting of 101/)
  end

  it "matches json over random documents with objects mixed in" do
    rng = Random.new(5)
    objs = [point.new(1, 2), Object.new.tap { |o| def o.to_s = "o" }, :sym, 3r, Class.new(String).new("sub")]
    1_000.times do
      v = RandomValue.value(rng)
      v = [v, objs.sample(random: rng)]
      same(v)
      same(v, method: :pretty_generate)
    end
  end

  it "without the json gem, hands to_json an options Hash and falls back to to_s" do
    out = IO.popen([RbConfig.ruby, "-I", File.expand_path("../tmp/#{RUBY_VERSION}", __dir__), "-rnupur_json", "-e", <<~RUBY], &:read)
      raise "json is loaded" if defined?(JSON)
      p = Class.new { def to_json(state) = (state.is_a?(Hash) ? state[:depth].to_s : "x") }
      o = Object.new
      def o.to_s = "plain"
      print NupurJSON.generate([[p.new], o, :sym])
    RUBY
    expect(out).to eq('[[2],"plain","sym"]')
  end
end
