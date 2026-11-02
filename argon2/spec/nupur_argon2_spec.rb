# frozen_string_literal: true

require "nupur_argon2"

RSpec.describe NupurArgon2 do
  # Small costs: the specs check the layer, not the hash's strength.
  let(:fast) { { m_cost: 64, t_cost: 1, p_cost: 1 } }

  # Each refused before any memory is reserved or work done: the costs
  # here would take seconds and a GiB if they were computed first.
  def refused_at_once(error, message, &call)
    t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    expect(&call).to raise_error(error, message)
    expect(Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0).to be < 0.5
  end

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
        .to raise_error(ArgumentError, /salt must be 8\.\.=48 bytes/)
      expect { NupurArgon2.hash("pw", output_len: 65, **fast) }
        .to raise_error(ArgumentError, /output_len/)
      expect { NupurArgon2.hash("pw", m_cost: 2**32, **fast.reject { |k, _| k == :m_cost }) }
        .to raise_error(ArgumentError, /out of range/)
      expect { NupurArgon2.hash("pw", m_cost: 2**30) }
        .to raise_error(ArgumentError, /cap/)
    end

    it "refuses an output or salt length a PHC string cannot hold, before the work" do
      big = { m_cost: 1 << 20, t_cost: 16 }
      [4, 9, 65].each do |n|
        refused_at_once(ArgumentError, /output_len must be 10\.\.=64/) { NupurArgon2.hash("pw", output_len: n, **big) }
      end
      [7, 49].each do |n|
        refused_at_once(ArgumentError, /salt must be 8\.\.=48/) { NupurArgon2.hash("pw", salt: "s" * n, **big) }
      end
      expect(NupurArgon2.hash("pw", salt: "s" * 48, output_len: 10, **fast)).to start_with("$argon2id$")
    end

    it "refuses an unknown keyword rather than ignore it" do
      expect { NupurArgon2.hash("pw", mcost: 262_144) }.to raise_error(ArgumentError, /unknown keyword: :mcost/)
      expect { NupurArgon2.hash("pw", **{ "m_cost" => 64 }) }.to raise_error(ArgumentError, /unknown keyword/)
    end

    it "answers every out-of-range Integer as ArgumentError" do
      [-1, 2**32, 2**64, -(2**64)].each do |n|
        expect { NupurArgon2.hash("pw", m_cost: n) }.to raise_error(ArgumentError, /m_cost is out of range/)
        expect { NupurArgon2.hash("pw", t_cost: n) }.to raise_error(ArgumentError, /t_cost is out of range/)
        expect { NupurArgon2.hash("pw", output_len: n, **fast) }.to raise_error(ArgumentError, /output_len/)
      end
    end

    it "caps the work, so no call runs for longer than the cap allows" do
      refused_at_once(ArgumentError, /m_cost \* t_cost .* cap/) { NupurArgon2.hash("pw", m_cost: 1 << 20, t_cost: 17) }
      refused_at_once(ArgumentError, /m_cost \* t_cost .* cap/) { NupurArgon2.hash("pw", m_cost: 64, t_cost: 2**31) }
      refused_at_once(ArgumentError, /p_cost .* cap of 64/) { NupurArgon2.hash("pw", m_cost: 1024, t_cost: 1, p_cost: 65) }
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

    it "refuses a hash string that asks for more work than the cap, before the work" do
      salt_hash = "c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc"
      refused_at_once(NupurArgon2::Error, /m_cost \* t_cost .* cap/) do
        NupurArgon2.verify("pw", "$argon2id$v=19$m=1048576,t=4294967295,p=1$#{salt_hash}")
      end
      refused_at_once(NupurArgon2::Error, /m_cost .* cap of 1 GiB/) do
        NupurArgon2.verify("pw", "$argon2id$v=19$m=2097152,t=1,p=1$#{salt_hash}")
      end
      refused_at_once(NupurArgon2::Error, /p_cost .* cap/) do
        NupurArgon2.verify("pw", "$argon2id$v=19$m=65536,t=1,p=65$#{salt_hash}")
      end
    end

    it "refuses an over-long hash string before copying it" do
      refused_at_once(NupurArgon2::Error, /at most 512 bytes/) { NupurArgon2.verify("pw", "$" * 50_000_000) }
    end

    it "refuses a PHC string with a NUL" do
      expect { NupurArgon2.verify("pw", "$argon2id\0") }.to raise_error(NupurArgon2::Error, /NUL/)
    end

    it "is a StandardError a bare rescue catches, unlike InternalError" do
      expect(NupurArgon2::Error.ancestors).to include(StandardError)
      expect(NupurArgon2::InternalError.ancestors).not_to include(StandardError)
    end
  end

  describe "lanes" do
    it "computes several lanes to the C reference implementation's answer" do
      # Answers of the argon2id gem 0.10.0 (the C reference implementation,
      # its lanes on threads of their own), "password" / "somesalt". p=16
      # is more lanes than this machine's threads, so threads share lanes.
      {
        [65_536, 2, 4] => "GpZ3sK/oH9p7VIiV56G/64Zo/8GaUw434IimaPqxwCo",
        [32_768, 3, 3] => "5++3ZzXCLxtIrLs5gTVFNMKqWfz6+MdG3yT47/jPe/8",
        [64, 1, 8] => "LQxwfrPwf9LZKBeBTPW026UE5QmirwAYTI/EW+MFG/g",
        [256, 1, 16] => "4Y1P9ieHrURkSXeKsCoITCBKBJcawfpcdoma514apaE"
      }.each do |(m, t, p), hash|
        phc = NupurArgon2.hash("password", salt: "somesalt", m_cost: m, t_cost: t, p_cost: p)
        expect(phc).to eq("$argon2id$v=19$m=#{m},t=#{t},p=#{p}$c29tZXNhbHQ$#{hash}")
        expect(NupurArgon2.verify("password", phc)).to be(true)
      end
    end

    it "leaves no thread behind, so a forked child hashes as its parent does" do
      skip "no fork" unless Process.respond_to?(:fork)
      phc = NupurArgon2.hash("pw", m_cost: 4_096, t_cost: 1, p_cost: 4)
      reader, writer = IO.pipe
      pid = fork do
        reader.close
        writer.write(NupurArgon2.verify("pw", phc) && NupurArgon2.hash("pw", m_cost: 4_096, t_cost: 1, p_cost: 4).start_with?("$argon2id$") ? "ok" : "no")
        writer.close
        exit!(0)
      end
      writer.close
      deadline = Time.now + 20
      sleep 0.05 until Process.waitpid(pid, Process::WNOHANG) || Time.now > deadline
      if Time.now > deadline
        Process.kill(:KILL, pid)
        Process.waitpid(pid)
        raise "the child hung"
      end
      expect(reader.read).to eq("ok")
    end

    it "runs no lane on rayon's global pool" do
      # In a fresh process: a pool another example made would hide one here.
      script = <<~RUBY
        require "nupur_argon2"
        tasks = -> { Dir.exist?("/proc/self/task") ? Dir.children("/proc/self/task").size : `ps -M -p \#{Process.pid}`.lines.size - 1 }
        before = tasks.()
        3.times { NupurArgon2.hash("pw", m_cost: 4_096, t_cost: 1, p_cost: 4) }
        # A call's pool is dropped as the call ends; its threads leave soon after.
        deadline = Time.now + 5
        sleep 0.05 until tasks.() <= before || Time.now > deadline
        print tasks.() - before
      RUBY
      out = IO.popen([RbConfig.ruby, *$LOAD_PATH.flat_map { ["-I", _1] }, "-e", script], &:read)
      expect(out).to eq("0")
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
