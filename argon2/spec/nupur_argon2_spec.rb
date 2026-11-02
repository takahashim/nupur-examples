# frozen_string_literal: true

require "nupur_argon2"

RSpec.describe NupurArgon2 do
  # Small costs: the specs check the layer, not the hash's strength.
  let(:fast) { { m_cost: 64, t_cost: 1, p_cost: 1 } }

  describe ".hash" do
    it "answers a PHC string that verifies" do
      phc = NupurArgon2.hash("hunter2", **fast)
      expect(phc).to start_with("$argon2id$v=19$m=64,t=1,p=1$")
      expect(phc.encoding).to eq(Encoding::UTF_8)
      expect(NupurArgon2.verify("hunter2", phc)).to be(true)
      expect(NupurArgon2.verify("hunter3", phc)).to be(false)
    end

    it "is deterministic for a given salt" do
      a = NupurArgon2.hash("pw", salt: "0123456789abcdef", **fast)
      b = NupurArgon2.hash("pw", salt: "0123456789abcdef", **fast)
      expect(a).to eq(b)
    end

    it "draws a fresh salt when none is given" do
      a = NupurArgon2.hash("pw", **fast)
      b = NupurArgon2.hash("pw", **fast)
      expect(a).not_to eq(b)
    end

    it "matches the reference implementation's known answer" do
      # The argon2 crate's known-answer test for argon2id v19, m=65536 t=2
      # p=1, "password" / "somesalt" (tests/kat.rs), which is the C reference
      # implementation's output. RFC 9106's own vector uses a secret and
      # associated data, which this extension does not take.
      phc = NupurArgon2.hash("password", salt: "somesalt", m_cost: 65_536, t_cost: 2, p_cost: 1)
      expect(phc).to eq(
        "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc"
      )
    end

    it "reads the password's bytes whatever their encoding" do
      bin = "\xFF\x00\xFE".b
      phc = NupurArgon2.hash(bin, salt: "0123456789abcdef", **fast)
      expect(NupurArgon2.verify(bin, phc)).to be(true)
      expect(NupurArgon2.verify("\xFF\x00\xFD".b, phc)).to be(false)
    end

    it "honours output_len" do
      phc = NupurArgon2.hash("pw", output_len: 64, **fast)
      hash_b64 = phc.split("$").last
      expect(hash_b64.length).to eq(86) # 64 bytes, unpadded base64
    end

    it "converts nothing: a password must be a String" do
      expect { NupurArgon2.hash(:sym, **fast) }
        .to raise_error(TypeError, /wrong argument type Symbol \(expected String\)/)
      expect { NupurArgon2.hash("pw", m_cost: "64") }
        .to raise_error(TypeError, /wrong argument type String \(expected Integer\)/)
    end

    it "refuses parameters Argon2 refuses, as ArgumentError" do
      expect { NupurArgon2.hash("pw", m_cost: 1, t_cost: 1, p_cost: 1) }
        .to raise_error(ArgumentError, /memory/i)
      expect { NupurArgon2.hash("pw", salt: "short", **fast) }
        .to raise_error(NupurArgon2::Error, /salt/i)
      expect { NupurArgon2.hash("pw", output_len: 65, **fast) }
        .to raise_error(ArgumentError, /output_len/)
      expect { NupurArgon2.hash("pw", m_cost: 2**32, **fast.reject { |k, _| k == :m_cost }) }
        .to raise_error(ArgumentError, /out of range/)
      expect { NupurArgon2.hash("pw", m_cost: 2**30) }
        .to raise_error(ArgumentError, /cap/)
    end

    it "takes exactly one positional argument" do
      expect { NupurArgon2.hash }.to raise_error(ArgumentError, /given 0, expected 1/)
      expect { NupurArgon2.hash("a", "b") }.to raise_error(ArgumentError, /given 2, expected 1/)
    end
  end

  describe ".verify" do
    it "refuses a hash of another algorithm, and a malformed one, as NupurArgon2::Error" do
      argon2i = "$argon2i$v=19$m=64,t=1,p=1$c29tZXNhbHQ$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
      expect { NupurArgon2.verify("pw", argon2i) }.to raise_error(NupurArgon2::Error, /argon2id/)
      expect { NupurArgon2.verify("pw", "not a hash") }.to raise_error(NupurArgon2::Error)
      expect { NupurArgon2.verify("pw", "") }.to raise_error(NupurArgon2::Error)
      expect { NupurArgon2.verify("pw", "$argon2id$v=19$m=64,t=1,p=1$c29tZXNhbHQ") }
        .to raise_error(NupurArgon2::Error, /no hash/)
    end

    it "refuses a PHC string with a NUL" do
      expect { NupurArgon2.verify("pw", "$argon2id\0") }.to raise_error(NupurArgon2::Error, /NUL/)
    end

    it "is a StandardError a bare rescue catches, unlike InternalError" do
      expect(NupurArgon2::Error.ancestors).to include(StandardError)
      expect(NupurArgon2::InternalError.ancestors).not_to include(StandardError)
    end
  end

  describe "the GVL" do
    it "is released while hashing: another thread runs meanwhile" do
      ticks = 0
      ticker = Thread.new { loop { ticks += 1; Thread.pass } }
      NupurArgon2.hash("pw", m_cost: 16_384, t_cost: 3, p_cost: 1)
      ticker.kill
      expect(ticks).to be > 0
    end
  end

  describe "Ractors" do
    it "hashes in several Ractors at once" do
      skip "no Ractor" unless defined?(Ractor)
      rs = 3.times.map do |i|
        Ractor.new(i) do |i|
          phc = NupurArgon2.hash("pw#{i}", m_cost: 64, t_cost: 1, p_cost: 1)
          NupurArgon2.verify("pw#{i}", phc)
        end
      end
      expect(rs.map { |r| Ractor.respond_to?(:value) ? r.value : r.take }).to all(be(true))
    end
  end
end
