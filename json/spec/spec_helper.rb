# frozen_string_literal: true

require "json"
require "nupur_json"

abort "these specs compare against json 3.1.0, not #{JSON::VERSION}" unless JSON::VERSION == "3.1.0"

# The json gem's answer and NupurJSON's for the same call: the same String,
# or an exception of the corresponding class from both.
module Same
  ERRORS = {
    JSON::NestingError => NupurJSON::NestingError,
    JSON::ParserError => NupurJSON::ParserError,
    JSON::GeneratorError => NupurJSON::GeneratorError,
  }.freeze

  def self.answer
    [:ok, yield]
  rescue Exception => e # rubocop:disable Lint/RescueException
    [:raise, e.class]
  end

  def self.translate(answer)
    return answer unless answer.first == :raise

    klass = answer.last
    mapped = ERRORS.find { |from, _| klass <= from }&.last
    [:raise, mapped || klass]
  end
end

RSpec::Matchers.define :answer_as_json_does do |json_call, nupur_call|
  match do |_|
    @json = Same.translate(Same.answer(&json_call))
    @nupur = Same.answer(&nupur_call)
    if @json.first == :ok && @nupur.first == :ok && @json.last.is_a?(Float) && @json.last.nan?
      next @nupur.last.is_a?(Float) && @nupur.last.nan?
    end
    @json == @nupur && (@json.first == :raise || @json.last.class == @nupur.last.class)
  end

  failure_message do |input|
    "for #{input.inspect}\n  json:  #{@json.inspect}\n  nupur: #{@nupur.inspect}"
  end
end

# A random value of the kinds generate writes natively.
module RandomValue
  STRINGS = ["", "a", "é", "😀", " ", "\u0000", "\t\n", "\"\\/", "\u007f", "日本語", "</script>"].freeze

  def self.float(rng)
    case rng.rand(4)
    when 0 then [0.0, -0.0, 0.1, 1.0, 1e15, 1e16, 1e-7, 1e-6, 5e-324, Float::MAX].sample(random: rng)
    when 1 then rng.rand * 10**rng.rand(-20..20)
    else
      loop do
        d = [rng.rand(2**64)].pack("Q").unpack1("D")
        return d if d.finite?
      end
    end
  end

  def self.scalar(rng)
    case rng.rand(8)
    when 0 then [nil, true, false].sample(random: rng)
    when 1 then rng.rand(-1000..1000)
    when 2 then rng.rand(-(2**80)..(2**80))
    when 3 then float(rng)
    when 4 then STRINGS.sample(random: rng)
    when 5 then Array.new(rng.rand(0..6)) { rng.rand(0x20..0x10FFFF) }.reject { (0xD800..0xDFFF).cover?(_1) }.pack("U*")
    when 6 then STRINGS.sample(random: rng).to_sym
    else rng.rand(2**62)
    end
  end

  def self.value(rng, depth = 0)
    return scalar(rng) if depth > 4 || rng.rand(3).zero?

    if rng.rand(2).zero?
      Array.new(rng.rand(0..4)) { value(rng, depth + 1) }
    else
      Array.new(rng.rand(0..4)).to_h { [rng.rand(2).zero? ? STRINGS.sample(random: rng) : "k#{rng.rand(9)}", value(rng, depth + 1)] }
    end
  end
end
