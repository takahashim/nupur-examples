# frozen_string_literal: true

require_relative "spec_helper"

RSpec.describe "editing a NupurJSON document" do
  let(:src) { '{"a" : [1, {"b":"x"}, 3], "c":{"d":[]}, "e":12345678901234567890}' }
  let(:doc) { NupurJSON.load(src) }

  it "answers a new document and leaves the receiver as it was" do
    d2 = doc.set(["a", 1, "b"], "y")
    expect(d2).to be_a(NupurJSON::Document)
    expect(d2).not_to equal(doc)
    expect(d2.to_ruby).to eq(JSON.parse(src).tap { _1["a"][1]["b"] = "y" })
    expect(doc.to_ruby).to eq(JSON.parse(src))
    expect(doc.raw_json).to eq(src)
  end

  it "replaces, appends a missing key, appends at an array's size" do
    expect(doc.set("e", nil).to_ruby["e"]).to be_nil
    expect(doc.set(["c", "z"], [1]).to_ruby["c"]).to eq({ "d" => [], "z" => [1] })
    expect(doc.set(["a", 3], 4).to_ruby["a"]).to eq([1, { "b" => "x" }, 3, 4])
    expect(doc.set(["a", -1], "last").to_ruby["a"]).to eq([1, { "b" => "x" }, "last"])
    expect(doc.set(["c", "d", 0], { "k" => "v" }).to_json).to eq(JSON.generate(JSON.parse(src).tap { _1["c"]["d"] << { "k" => "v" } }))
    expect(doc.set(:new, true).to_ruby["new"]).to be(true)
    expect(doc.set([], [1, 2]).to_ruby).to eq([1, 2])
  end

  it "deletes an element or a pair" do
    expect(doc.delete(["a", 0]).to_ruby["a"]).to eq([{ "b" => "x" }, 3])
    expect(doc.delete(["a", -1]).to_ruby["a"]).to eq([1, { "b" => "x" }])
    expect(doc.delete("c").to_ruby.keys).to eq(%w[a e])
    expect(doc.delete(["a", 1, "b"]).to_ruby["a"]).to eq([1, {}, 3])
    expect(doc.delete(["a", 1, "b"]).to_json).to eq('{"a":[1,{},3],"c":{"d":[]},"e":12345678901234567890}')
  end

  it "refuses a path that reaches nothing, rather than padding or creating" do
    expect { doc.set(["a", 5], 1) }.to raise_error(NupurJSON::PathError, /past the end/)
    expect { doc.set(["a", -4], 1) }.to raise_error(NupurJSON::PathError)
    expect { doc.set(%w[x y], 1) }.to raise_error(NupurJSON::PathError, /not there/)
    expect { doc.set(["e", "f"], 1) }.to raise_error(NupurJSON::PathError, /not a container/)
    expect { doc.delete(["a", 3]) }.to raise_error(NupurJSON::PathError, /nothing to delete/)
    expect { doc.delete("zz") }.to raise_error(NupurJSON::PathError)
    expect { doc.delete([]) }.to raise_error(NupurJSON::PathError)
    expect { doc.set([1.5], 1) }.to raise_error(TypeError)
    expect(NupurJSON::PathError.ancestors).to include(NupurJSON::JSONError)
  end

  it "reads a key as UTF-8 text, in whatever encoding it comes" do
    utf16 = "a".encode("UTF-16LE")
    expect(doc[utf16]).to be_a(NupurJSON::Node)
    expect(doc.dig(utf16, 1, "b".encode("UTF-16BE"))).to eq("x")
    expect(doc.set([utf16, 0], 9).to_ruby["a"]).to eq([9, { "b" => "x" }, 3])
    added = doc.set(["é".encode("ISO-8859-1")], 1)
    expect(added.keys.last).to eq("é")
    expect(added.keys.last.encoding).to eq(Encoding::UTF_8)
    expect(added.to_json).to end_with(',"é":1}')
    expect(doc.delete(utf16).to_ruby.keys).to eq(%w[c e])
  end

  it "refuses a key with no UTF-8 form, and finds nothing under one" do
    expect(doc["\xFF".b]).to be_nil
    expect(doc.dig("\xFF".b, 0)).to be_nil
    expect { doc.set(["\xFF".b], 1) }.to raise_error(ArgumentError, /UTF-8/)
    expect { doc.set(["\xFF".dup.force_encoding("UTF-8")], 1) }.to raise_error(ArgumentError, /UTF-8/)
    expect { doc.delete(["\xFF".b]) }.to raise_error(NupurJSON::PathError)
    expect(doc.to_json.valid_encoding?).to be(true)
  end

  it "writes the value as generate does, refusing what generate refuses" do
    expect { doc.set("a", Float::NAN) }.to raise_error(NupurJSON::GeneratorError)
    expect(doc.set("a", [1.0, "q\"\n", 2**70, :sym]).to_ruby["a"]).to eq([1.0, "q\"\n", 2**70, "sym"])
    expect(doc.to_ruby["e"]).to eq(12345678901234567890)
  end

  it "keeps raw_json for what no edit touched, and refuses it for what one did" do
    d2 = doc.set(["a", 1, "b"], "y")
    expect(d2["c"].raw_json).to eq('{"d":[]}')
    expect { d2.raw_json }.to raise_error(NupurJSON::JSONError, /edit/)
    expect { d2["a"].raw_json }.to raise_error(NupurJSON::JSONError)
    expect { d2["a"][1].raw_json }.to raise_error(NupurJSON::JSONError)
    expect { doc.set("n", [1]).dig("n").raw_json }.to raise_error(NupurJSON::JSONError)
    expect(doc["a"].raw_json).to eq('[1, {"b":"x"}, 3]')
  end

  it "keeps a Node of the old document reading the old document" do
    node = doc["a"]
    doc.set("a", 0)
    GC.start
    expect(node.to_ruby).to eq([1, { "b" => "x" }, 3])
  end

  it "answers a document shareable between Ractors" do
    d2 = doc.set("a", [1])
    expect(Ractor.shareable?(d2)).to be(true)
    expect(Ractor.new(d2) { |d| d.to_json }.then { |r| r.respond_to?(:value) ? r.value : r.take }).to eq('{"a":[1],"c":{"d":[]},"e":12345678901234567890}')
  end

  it "edits as the same edit of the Ruby value does, chained, at random" do
    rng = Random.new(21)
    paths = lambda do |v, prefix = []|
      inner = case v
              when Array then v.each_index.flat_map { |i| paths.(v[i], prefix + [i]) }
              when Hash then v.flat_map { |k, x| paths.(x, prefix + [k]) }
              else []
              end
      [prefix] + inner
    end
    300.times do
      model = [RandomValue.value(rng), { "k" => RandomValue.value(rng) }]
      text = rng.rand(2).zero? ? JSON.generate(model) : JSON.pretty_generate(model)
      model = JSON.parse(text)
      d = NupurJSON.load(text)
      6.times do
        path = paths.(model).reject(&:empty?).sample(random: rng) or break
        parent = path[0..-2].empty? ? model : model.dig(*path[0..-2])
        if rng.rand(3).zero?
          d = d.delete(path)
          parent.is_a?(Array) ? parent.delete_at(path[-1]) : parent.delete(path[-1])
        else
          v = JSON.parse(JSON.generate([RandomValue.value(rng)]))[0]
          if parent.is_a?(Hash) && rng.rand(3).zero?
            path = path[0..-2] + ["new#{rng.rand(1000)}"]
          elsif parent.is_a?(Array) && rng.rand(3).zero?
            path = path[0..-2] + [parent.size]
          end
          d = d.set(path, v)
          parent[path[-1]] = v
        end
        expect(d.to_ruby).to eq(model)
        expect(d.to_json).to eq(JSON.generate(model))
      end
    end
  end

  it "edits a large document, whose writer then splits across threads" do
    rows = Array.new(30_000) { |i| { "i" => i, "s" => "v#{i}" } }
    d = NupurJSON.load(JSON.generate(rows))
    d = d.set([15_000, "s"], "edited").delete([0]).set([29_999], [1.5])
    rows[15_000]["s"] = "edited"
    rows.shift
    rows[29_999] = [1.5]
    expect(d.to_json).to eq(JSON.generate(rows))
    expect(d[100].raw_json).to eq(JSON.generate(rows[100]))
  end
end
