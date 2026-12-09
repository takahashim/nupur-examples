# frozen_string_literal: true

# The Ruby side of the `gc_probe` jig (src/probe.rs): while a parse runs,
# which of Ruby's GC roots keep the last parsed document alive, and through
# what. Build the jig in and run a corpus:
#
#   NUPUR_JSON_FEATURES=gc_probe rake compile   # or a separate build dir
#   ruby -I tmp/<ruby> tools/gc_probe.rb path/to/doc.json [runs]
#
# The extension calls NupurProbe.at_run at a machine run of each parse
# (NUPUR_PROBE_AT, 400 by default) with the last document's object_ids,
# and at the run after;
# this searches breadth first from each root category's objects, through
# ObjectSpace.reachable_objects_from, and prints the shortest path to one.
require "objspace"
require "nupur_json"

module NupurProbe
  LIMIT = Integer(ENV.fetch("NUPUR_PROBE_LIMIT", "300000"))

  def self.describe(o)
    case o
    when ObjectSpace::InternalObjectWrapper then "internal #{o.type}"
    when Array then "Array(#{o.size})"
    when Hash then "Hash(#{o.size})"
    when Module then o.inspect[0, 40]
    else o.class.to_s
    end
  rescue StandardError
    "?"
  end

  # The last document's containers, kept weakly: a GC frees those nothing
  # else holds.
  def self.on_result(doc)
    @weak = ObjectSpace::WeakMap.new
    @total = 0
    stack = [doc]
    until stack.empty?
      o = stack.pop
      next unless o.is_a?(Array) || o.is_a?(Hash)
      @weak[o] = true
      @total += 1
      o.is_a?(Array) ? stack.concat(o) : stack.concat(o.values)
    end
    nil
  end

  # Phase 0, at run NUPUR_PROBE_AT: with NUPUR_PROBE_NATURAL, turn GC.stress
  # on, so the parse's own allocations start GCs where they happen - deep in
  # a machine run - until phase 1, at the next run, turns it off. Then count
  # what of the last document survived.
  def self.at_run(root_id, ids, phase)
    natural = ENV["NUPUR_PROBE_NATURAL"]
    if phase.zero? && natural
      @c0 = GC.count
      GC.stress = true
      return
    end
    return if phase == 1 && !natural
    GC.stress = false if natural
    if @weak
      GC.start(full_mark: false, immediate_sweep: true) unless natural
      alive = 0
      @weak.each_key { alive += 1 }
      how = natural ? "#{GC.count - @c0} GCs the parse's allocations started" : "a minor GC from Ruby"
      warn "gc_probe: after #{how}, #{alive} of the last document's #{@total} containers alive; " \
           "#{GC.stat(:heap_marked_slots)} slots marked, #{GC.stat(:old_objects)} old"
      return if ENV["NUPUR_PROBE_PATHS"].nil?
    end
    last = ids.to_h { |i| [i, true] }
    found = []
    ObjectSpace.reachable_objects_from_root.each do |cat, objs|
      seen = {}
      queue = objs.map { |o| [o, [describe(o)]] }
      until queue.empty? || seen.size > LIMIT
        o, path = queue.shift
        id = o.object_id
        next if seen[id]
        seen[id] = true
        if last[id]
          found << "#{cat}: #{path.join(" -> ")}#{id == root_id ? " (the root)" : ""}"
          break
        end
        (ObjectSpace.reachable_objects_from(o) || []).each do |x|
          queue << [x, path + [describe(x)]] unless seen[x.object_id]
        end
      end
    end
    warn(found.empty? ? "gc_probe: no root reaches the last document" : "gc_probe: the last document is reached:\n  #{found.join("\n  ")}")
  end
end

src = File.read(ARGV.fetch(0))
Integer(ARGV.fetch(1, "4")).times { NupurJSON.parse(src) }
