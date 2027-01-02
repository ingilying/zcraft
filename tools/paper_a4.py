"""Sample A4–A8 lifecycle transitions from a frozen, disposable Paper world."""
from itertools import product
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import re
import sys

from paper_server_behavior import paper_server, probe_position


def scene(console, families=False, endermites=False, spiders=False, skeletons=False, silverfish=False, zombies=False, drowned=False, enderman=False, cubes=False, sulfur=False, phantom=False, witch=False, bat=False, ocelot=False, cat=False, wolf=False, parrot=False, panda=False, strider=False, fox=False, equines=False, bees=False, puffers=False, schools=False, marine=False, guardians=False, turtles=False, frogs=False, hunters=False, fire=False, armadillo=False, goat=False, helpers=False, camels=False, happy_ghast=False, piglins=False, hoglins=False):
    console.read_until(lambda line: "Done (" in line and "For help" in line, 180)
    console.command("tick freeze", "time set midnight", "difficulty normal",
                    "gamerule minecraft:spawn_mobs false", "gamerule minecraft:mob_griefing false",
                    "forceload add 0 -16 47 31")
    for x, z in product((0, 16, 32), (-16, 0, 16)):
        for _ in range(100):
            if "[Server] READY" in console.command(f"execute if loaded {x} 80 {z} run say READY"):
                break
        else:
            raise RuntimeError("Unloaded A4 probe chunk")
    animals = ["cow", "mooshroom", "sheep", "pig", "chicken"]
    console.command("fill 0 79 -16 47 79 31 dirt")
    if parrot:
        return parrot_scene(console)
    if helpers:
        return helper_scene(console)
    if camels:
        return camel_scene(console)
    if happy_ghast:
        return happy_ghast_scene(console)
    if piglins:
        return piglins_scene(console)
    if hoglins:
        return hoglins_scene(console)
    if goat:
        return goat_scene(console)
    if armadillo:
        return armadillo_scene(console)
    if fire:
        return fire_scene(console)
    if hunters:
        return hunter_scene(console)
    if frogs:
        return frog_scene(console)
    if turtles:
        return turtle_scene(console)
    if guardians:
        return guardian_scene(console)
    if marine:
        return marine_scene(console)
    if schools:
        return school_scene(console)
    if puffers:
        return puffer_scene(console)
    if bees:
        return bee_scene(console)
    if equines:
        return equine_scene(console)
    if fox:
        return fox_scene(console)
    if strider:
        return strider_scene(console)
    if panda:
        return panda_scene(console)
    if wolf:
        return wolf_scene(console)
    if cat:
        return cat_scene(console)
    if ocelot:
        return ocelot_scene(console)
    if bat:
        return bat_scene(console)
    if witch:
        return witch_scene(console)
    if phantom:
        return phantom_scene(console)
    if cubes:
        return cube_scene(console)
    if sulfur:
        return sulfur_scene(console)
    if enderman:
        return enderman_scene(console)
    if drowned:
        return drowned_scene(console)
    if zombies:
        return zombie_variant_scene(console)
    if silverfish:
        return silverfish_scene(console)
    if skeletons:
        return skeleton_scene(console)
    if spiders:
        return spider_scene(console)
    if endermites:
        return endermite_scene(console)
    if families:
        return family_scene(console, animals)
    console.command(
        "fill 12 80 5 14 83 7 water",
        'summon creeper 3.5 80 4.5 {NoAI:1b,ignited:1b,Fuse:3s,PersistenceRequired:1b}',
        'summon zombie 13.5 80 6.5 {DrownedConversionTime:1,PersistenceRequired:1b}',
        'summon skeleton 22.5 80 6.5 {PersistenceRequired:1b,Tags:["skeleton_probe"]}',
        'summon wolf 20.5 80 6.5 {NoAI:1b}',
        *(f'summon {name} {10 + i*4}.5 80 13.5 {{Age:-2,PersistenceRequired:1b}}'
          for i, name in enumerate(animals)))
    frames = []
    previous = 0
    escaped = False
    for tick in [0, 1, 2, 3, 4, 20, 40, 60]:
        if tick:
            console.step(tick - previous)
        previous = tick
        checks = {"creeper": 'entity @e[type=creeper]',
                  "floor": "block 3 79 4 dirt",
                  "zombie": "entity @e[type=zombie]",
                  "drowned": "entity @e[type=drowned]"}
        # Console chat broadcasts may arrive out of order. Snapshot the
        # conditions synchronously and read one compound with explicit zeros.
        out = console.command(
            "data modify storage zcraft:a4 flags set value {}",
            *(f"execute store success storage zcraft:a4 flags.{name} int 1 if {cond}"
              for name, cond in checks.items()),
            "data get storage zcraft:a4 flags",
            *(f"data get entity @e[type={kind},limit=1] Age" for kind in animals),
        )
        flags = {name: value == "1" for name, value in
                 re.findall(r"\b(\w+): ([01])(?=[,}])", out)}
        if flags.keys() != checks.keys():
            raise RuntimeError(out)
        ages = list(map(int, re.findall(r"entity data: (-?\d+)", out)))
        if len(ages) != len(animals):
            raise RuntimeError(out)
        x, _, z = probe_position(console, "skeleton_probe")
        escaped |= (x - 20.5)**2 + (z - 6.5)**2 > 9
        frames.append({
            "tick": tick,
            **flags,
            "ages": ages,
            "escaped": escaped if tick == 60 else None,
        })
    return frames


def enderman_scene(console):
    # Part 1: Enderman takes water damage & teleports out of water; arrow immunity + teleport;
    # targets Endermite and kills/damages it.
    console.command(
        "time set midnight",
        "gamerule minecraft:mob_griefing true",
        "fill 3 79 3 5 79 5 dirt",
        "fill 3 80 3 5 80 5 water",
        'summon enderman 4.5 80 4.5 {PersistenceRequired:1b,Tags:["em_water"]}',
        'summon enderman 20.5 80 4.5 {PersistenceRequired:1b,Tags:["em_mite"]}',
        'summon endermite 21.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["t_mite"]}',
        'summon enderman 32.5 80 4.5 {PersistenceRequired:1b,Tags:["em_arrow"]}',
        'summon arrow 32.5 82.0 3.0 {Motion:[0.0d,0.0d,1.5d]}',
    )
    console.step(40)
    wx, wy, wz = probe_position(console, "em_water")
    water_hp = float(re.search(r"entity data: ([0-9.]+)f", console.command("data get entity @e[tag=em_water,limit=1] Health")).group(1))
    ax, ay, az = probe_position(console, "em_arrow")
    arrow_hp = float(re.search(r"entity data: ([0-9.]+)f", console.command("data get entity @e[tag=em_arrow,limit=1] Health")).group(1))
    mite_hp_str = console.command("data get entity @e[tag=t_mite,limit=1] Health")
    mite_hit = ("No entity was found" in mite_hp_str) or (float(re.search(r"entity data: ([0-9.]+)f", mite_hp_str).group(1)) < 8.0)

    # Part 2: EndermanTakeBlock with mob_griefing=true vs false (dirt around enderman).
    console.command(
        "kill @e[type=enderman]", "kill @e[type=endermite]",
        "fill 3 80 3 5 80 5 air",
        "fill 10 80 10 14 81 14 dirt", "fill 11 80 11 13 81 13 air",
        'summon enderman 12.5 80 12.5 {PersistenceRequired:1b,Tags:["em_take"]}',
    )
    console.step(120)
    carried_out = console.command("data get entity @e[tag=em_take,limit=1] carriedBlockState")
    took_block = "minecraft:dirt" in carried_out

    return [{
        "water_hurts_and_teleports": water_hp < 40.0 and ((wx - 4.5)**2 + (wz - 4.5)**2 > 2.0),
        "arrow_no_damage_and_teleports": arrow_hp == 40.0 and ((ax - 32.5)**2 + (az - 4.5)**2 > 2.0),
        "targets_and_hits_endermite": mite_hit,
        "takes_holdable_block": took_block,
    }]


def drowned_scene(console):
    # Part 1 (midnight): Drowned with trident throws trident at iron golem (within 10 blocks);
    # unarmed drowned targets axolotl and deals melee damage; drowned hurt by drowned does NOT retaliate.
    console.command(
        "time set midnight",
        'summon drowned 4.5 80 4.5 {PersistenceRequired:1b,equipment:{mainhand:{id:"minecraft:trident",count:1}},Tags:["d_tri"]}',
        'summon iron_golem 11.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_tri"]}',
        "fill 17 80 3 21 82 6 glass", "fill 18 80 4 20 82 5 water",
        'summon drowned 18.5 80 4.5 {PersistenceRequired:1b,Tags:["d_axo"]}',
        'summon axolotl 19.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["t_axo"]}',
        'summon drowned 28.5 80 4.5 {PersistenceRequired:1b,Tags:["d_self1"]}',
        'summon drowned 30.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["d_self2"]}',
        "damage @e[tag=d_self1,limit=1] 1 minecraft:generic by @e[tag=d_self2,limit=1]",
    )
    console.step(200)
    g_hp = float(re.search(r"entity data: ([0-9.]+)f", console.command("data get entity @e[tag=g_tri,limit=1] Health")).group(1))
    axo_out = console.command(
        "data modify storage zcraft:a5 dr set value {self2_hp:20}",
        "execute store result storage zcraft:a5 dr.self2_hp int 1 run data get entity @e[tag=d_self2,limit=1] Health",
        "data get storage zcraft:a5 dr",
    )
    axo_hp_str = console.command("data get entity @e[tag=t_axo,limit=1] Health")
    axo_damaged = ("No entity was found" in axo_hp_str) or (float(re.search(r"entity data: ([0-9.]+)f", axo_hp_str).group(1)) < 14.0)
    self2_hp = int(re.search(r"self2_hp: (\d+)", axo_out).group(1))

    # Part 2 (noon): DrownedGoToWater moves dry drowned into nearby water pool;
    # unarmed drowned in daylight does NOT melee a dry villager (okTarget false).
    console.command(
        "kill @e[type=drowned]", "kill @e[type=iron_golem]", "kill @e[type=axolotl]", "kill @e[type=trident]",
        "fill 17 80 3 21 82 6 air",
        "time set noon",
        "fill 1 79 10 9 79 18 dirt",
        "fill 3 79 12 7 79 16 water",
        'summon drowned 2.5 80 14.5 {PersistenceRequired:1b,equipment:{head:{id:"minecraft:iron_helmet",count:1}},Tags:["d_gowater"]}',
        'summon drowned 24.5 80 14.5 {PersistenceRequired:1b,equipment:{head:{id:"minecraft:iron_helmet",count:1}},Tags:["d_day_melee"]}',
        'summon villager 25.5 80 14.5 {NoAI:1b,PersistenceRequired:1b,Tags:["v_day"]}',
    )
    console.step(80)
    gx, gy, gz = probe_position(console, "d_gowater")
    went_to_water = (3.0 <= gx <= 8.0 and 12.0 <= gz <= 17.0)
    v_day_hp = float(re.search(r"entity data: ([0-9.]+)f", console.command("data get entity @e[tag=v_day,limit=1] Health")).group(1))

    # Part 3 (noon, dry): Trident drowned (far from water, no villager) DOES shoot a dry iron golem in daylight.
    console.command(
        "kill @e[type=drowned]", "kill @e[type=villager]",
        "fill 3 79 12 7 79 16 dirt",
        'summon drowned 24.5 80 14.5 {PersistenceRequired:1b,equipment:{head:{id:"minecraft:iron_helmet",count:1},mainhand:{id:"minecraft:trident",count:1}},Tags:["d_day_tri"]}',
        'summon iron_golem 30.5 80 14.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_day"]}',
    )
    console.step(200)
    g_day_hp = float(re.search(r"entity data: ([0-9.]+)f", console.command("data get entity @e[tag=g_day,limit=1] Health")).group(1))

    return [{
        "trident_hits_at_range": g_hp < 100.0,
        "targets_and_hits_axolotl": axo_damaged,
        "ignores_drowned_hurt_by": self2_hp == 20,
        "day_goes_to_water": went_to_water,
        "day_melee_blocked_on_dry_target": v_day_hp == 20.0,
        "day_trident_hits_dry_target": g_day_hp < 100.0,
    }]


def zombie_variant_scene(console):
    # Part 1: Husk bare-hand melee applies hunger (140t on Normal); sword-holding husk does not.
    console.command(
        "fill 1 80 1 7 82 7 glass", "fill 2 80 2 6 82 6 air",
        "fill 9 80 1 15 82 7 glass", "fill 10 80 2 14 82 6 air",
        'summon villager 4.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["v_bare"]}',
        'summon husk 3.5 80 4.5 {PersistenceRequired:1b,Tags:["h_bare"]}',
        "damage @e[tag=h_bare,limit=1] 1 minecraft:generic by @e[tag=v_bare,limit=1]",
        'summon villager 12.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["v_sword"]}',
        'summon husk 11.5 80 4.5 {PersistenceRequired:1b,equipment:{mainhand:{id:"minecraft:wooden_sword",count:1}},Tags:["h_sword"]}',
        "damage @e[tag=h_sword,limit=1] 1 minecraft:generic by @e[tag=v_sword,limit=1]",
    )
    console.step(60)
    bare_out = console.command("data get entity @e[tag=v_bare,limit=1] active_effects")
    sword_out = console.command("data get entity @e[tag=v_sword,limit=1] active_effects")
    bare_hunger = "minecraft:hunger" in bare_out
    sword_hunger = "minecraft:hunger" in sword_out

    # Part 2: Husk noon sunlight immunity & water conversion (Husk -> Zombie); ZombieVillager stays unconverted in water.
    console.command(
        "kill @e[type=husk]", "kill @e[type=villager]",
        "time set noon",
        'summon husk 20.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["h_sun"]}',
        "fill 23 80 3 25 83 5 water",
        "fill 27 80 3 29 83 5 water",
        'summon husk 24.5 80 4.5 {DrownedConversionTime:5,PersistenceRequired:1b,Tags:["h_water"]}',
        'summon zombie_villager 28.5 80 4.5 {InWaterTime:600,DrownedConversionTime:5,PersistenceRequired:1b,Tags:["zv_water"]}',
    )
    console.step(40)
    sun_out = console.command("data get entity @e[tag=h_sun,limit=1] Fire")
    husk_sun_fire = int(re.search(r"entity data: (-?\d+)", sun_out).group(1)) > 0
    water_out = console.command(
        "data modify storage zcraft:a5 zv set value {zombies:0,drowned:0,zv:0}",
        "execute store result storage zcraft:a5 zv.zombies int 1 if entity @e[type=zombie]",
        "execute store result storage zcraft:a5 zv.drowned int 1 if entity @e[type=drowned]",
        "execute store result storage zcraft:a5 zv.zv int 1 if entity @e[type=zombie_villager]",
        "data get storage zcraft:a5 zv",
    )
    w = {k: int(v) for k, v in re.findall(r"\b(zombies|drowned|zv): (\d+)", water_out)}

    # Part 3: ZombieVillager curing retains Strength & aggression during curing, then becomes Villager with preserved VillagerData + Xp + Nausea.
    console.command(
        "kill @e[type=husk]", "kill @e[type=zombie]", "kill @e[type=drowned]", "kill @e[type=zombie_villager]",
        "time set midnight",
        'summon zombie_villager 4.5 80 12.5 {NoAI:1b,PersistenceRequired:1b,ConversionTime:15,Xp:50,VillagerData:{type:"minecraft:desert",profession:"minecraft:librarian",level:3},Tags:["zv_cure"]}',
    )
    console.step(5)
    curing_fx = console.command("data get entity @e[tag=zv_cure,limit=1] active_effects")
    curing_has_strength = "minecraft:strength" in curing_fx
    console.step(20)
    cured_vd = console.command("data get entity @e[type=villager,limit=1] VillagerData")
    cured_xp = console.command("data get entity @e[type=villager,limit=1] Xp")
    cured_fx = console.command("data get entity @e[type=villager,limit=1] active_effects")
    zv_left = console.command(
        "data modify storage zcraft:a5 zv2 set value {zv:0,v:0}",
        "execute store result storage zcraft:a5 zv2.zv int 1 if entity @e[type=zombie_villager]",
        "execute store result storage zcraft:a5 zv2.v int 1 if entity @e[type=villager]",
        "data get storage zcraft:a5 zv2",
    )
    c = {k: int(v) for k, v in re.findall(r"\b(zv|v): (\d+)", zv_left)}

    return [{
        "husk_bare_applies_hunger": bare_hunger,
        "husk_sword_no_hunger": not sword_hunger,
        "husk_no_sunburn": not husk_sun_fire,
        "husk_water_converts_to_zombie": w.get("zombies", 0) == 1 and w.get("drowned", 0) == 0,
        "zv_no_water_conversion": w.get("zv", 0) == 1,
        "zv_curing_has_strength": curing_has_strength,
        "zv_cured_to_villager": c.get("zv", 0) == 0 and c.get("v", 0) == 1,
        "zv_preserved_villager_data": "desert" in cured_vd and "librarian" in cured_vd and "level: 3" in cured_vd,
        "zv_preserved_xp": "entity data: 50" in cured_xp,
        "zv_cured_has_nausea": "minecraft:nausea" in cured_fx,
    }]


def silverfish_scene(console):
    # Part 1: mob_griefing true -> merge into stone & wake infested_stone into air + new silverfish.
    # Keep merge and wake pens >16 blocks apart so HurtByTargetGoal.setAlertOthers() does not alert sf_merge_on.
    console.command(
        "fill 0 79 -16 47 79 31 dirt",
        "gamerule minecraft:mob_griefing true",
        "fill 3 79 3 5 81 5 stone", "setblock 4 80 4 air",
        'summon silverfish 4.5 80 4.5 {PersistenceRequired:1b,Tags:["sf_merge_on"]}',
        "setblock 26 80 4 infested_stone",
        'summon silverfish 24.5 80 4.5 {PersistenceRequired:1b,Tags:["sf_wake_on"]}',
        'summon cow 24.5 80 8.5 {NoAI:1b,PersistenceRequired:1b,Tags:["sf_cow"]}',
        "damage @e[tag=sf_wake_on,limit=1] 1 minecraft:generic by @e[tag=sf_cow,limit=1]",
    )
    console.step(120)
    out = console.command(
        "data modify storage zcraft:a5 sf set value {merged_gone:0,infested_made:0,woke_air:0,wake_count:0}",
        "execute unless entity @e[tag=sf_merge_on] run data modify storage zcraft:a5 sf.merged_gone set value 1",
        "execute if block 4 79 4 infested_stone run data modify storage zcraft:a5 sf.infested_made set value 1",
        "execute if block 4 81 4 infested_stone run data modify storage zcraft:a5 sf.infested_made set value 1",
        "execute if block 3 80 4 infested_stone run data modify storage zcraft:a5 sf.infested_made set value 1",
        "execute if block 5 80 4 infested_stone run data modify storage zcraft:a5 sf.infested_made set value 1",
        "execute if block 4 80 3 infested_stone run data modify storage zcraft:a5 sf.infested_made set value 1",
        "execute if block 4 80 5 infested_stone run data modify storage zcraft:a5 sf.infested_made set value 1",
        "execute if block 26 80 4 air run data modify storage zcraft:a5 sf.woke_air set value 1",
        "execute store result storage zcraft:a5 sf.wake_count int 1 if entity @e[type=silverfish]",
        "data get storage zcraft:a5 sf",
    )
    on = {k: int(v) for k, v in re.findall(r"\b(merged_gone|infested_made|woke_air|wake_count): (\d+)", out)}
    if len(on) != 4:
        raise RuntimeError(out)

    # Part 2: mob_griefing false -> no merge; wake converts infested_deepslate[axis=x] to deepslate[axis=x] with no extra spawn.
    console.command(
        "kill @e[type=silverfish]",
        "gamerule minecraft:mob_griefing false",
        "fill 3 79 11 5 81 13 stone", "setblock 4 80 12 air",
        'summon silverfish 4.5 80 12.5 {PersistenceRequired:1b,Tags:["sf_merge_off"]}',
        "setblock 30 80 4 infested_deepslate[axis=x]",
        'summon silverfish 28.5 80 4.5 {PersistenceRequired:1b,Tags:["sf_wake_off"]}',
        "damage @e[tag=sf_wake_off,limit=1] 1 minecraft:generic by @e[tag=sf_cow,limit=1]",
    )
    console.step(120)
    out = console.command(
        "data modify storage zcraft:a5 sf2 set value {merge_kept:0,woke_deepslate_x:0,total:0}",
        "execute if entity @e[tag=sf_merge_off] run data modify storage zcraft:a5 sf2.merge_kept set value 1",
        "execute if block 30 80 4 deepslate[axis=x] run data modify storage zcraft:a5 sf2.woke_deepslate_x set value 1",
        "execute store result storage zcraft:a5 sf2.total int 1 if entity @e[type=silverfish]",
        "data get storage zcraft:a5 sf2",
    )
    off = {k: int(v) for k, v in re.findall(r"\b(merge_kept|woke_deepslate_x|total): (\d+)", out)}
    if len(off) != 3:
        raise RuntimeError(out)

    return [{
        "grief_on_merged": on["merged_gone"] == 1 and on["infested_made"] == 1,
        "grief_on_woke_block": on["woke_air"] == 1,
        "grief_on_spawned_friend": on["wake_count"] >= 2,
        "grief_off_no_merge": off["merge_kept"] == 1,
        "grief_off_woke_to_host_axis": off["woke_deepslate_x"] == 1,
        "grief_off_no_extra_spawn": off["total"] == 2,
    }]


def skeleton_scene(console):
    # Midnight arrow effects (bogged=poison 100t, stray=slowness 600t, parched=weakness 600t,
    # wither_skeleton w/ bow=flame arrow; default wither_skeleton w/ sword=wither 200t).
    console.command(
        "fill 0 79 -16 47 79 31 stone",
        "difficulty normal",
        'summon bogged 4.5 80 4.5 {PersistenceRequired:1b,equipment:{mainhand:{id:"minecraft:bow",count:1}},Tags:["sk_bogged"]}',
        'summon iron_golem 10.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_bogged"]}',
        'summon stray 4.5 80 12.5 {PersistenceRequired:1b,equipment:{mainhand:{id:"minecraft:bow",count:1}},Tags:["sk_stray"]}',
        'summon iron_golem 10.5 80 12.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_stray"]}',
        'summon parched 4.5 80 20.5 {PersistenceRequired:1b,equipment:{mainhand:{id:"minecraft:bow",count:1}},Tags:["sk_parched"]}',
        'summon iron_golem 10.5 80 20.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_parched"]}',
        'summon wither_skeleton 22.5 80 4.5 {PersistenceRequired:1b,equipment:{mainhand:{id:"minecraft:bow",count:1}},Tags:["sk_wbow"]}',
        'summon iron_golem 28.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_wbow"]}',
        'summon wither_skeleton 22.5 80 12.5 {PersistenceRequired:1b,equipment:{mainhand:{id:"minecraft:stone_sword",count:1}},Tags:["sk_wsword"]}',
        'summon iron_golem 24.0 80 12.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_wsword"]}',
        "effect give @e[tag=sk_parched] minecraft:weakness 10 0",
        "effect give @e[tag=sk_wsword] minecraft:wither 10 0",
    )
    out = console.command(
        "data modify storage zcraft:a5 sk set value {parched_weak:0,wither_wither:0}",
        "execute if data entity @e[tag=sk_parched,limit=1] active_effects[0] run data modify storage zcraft:a5 sk.parched_weak set value 1",
        "execute if data entity @e[tag=sk_wsword,limit=1] active_effects[0] run data modify storage zcraft:a5 sk.wither_wither set value 1",
        "data get storage zcraft:a5 sk",
    )
    imm = {k: int(v) == 0 for k, v in re.findall(r"\b(parched_weak|wither_wither): (\d+)", out)}
    if len(imm) != 2:
        raise RuntimeError(out)
    console.step(60)
    out = console.command(
        "data modify storage zcraft:a5 eff set value {bogged:-1,stray:-1,parched:-1,wsword:-1,wbow_fire:0}",
        'execute if data entity @e[tag=g_bogged,limit=1] active_effects[{id:"minecraft:poison"}] '
        'store result storage zcraft:a5 eff.bogged int 1 run data get entity @e[tag=g_bogged,limit=1] active_effects[{id:"minecraft:poison"}].duration',
        'execute if data entity @e[tag=g_stray,limit=1] active_effects[{id:"minecraft:slowness"}] '
        'store result storage zcraft:a5 eff.stray int 1 run data get entity @e[tag=g_stray,limit=1] active_effects[{id:"minecraft:slowness"}].duration',
        'execute if data entity @e[tag=g_parched,limit=1] active_effects[{id:"minecraft:weakness"}] '
        'store result storage zcraft:a5 eff.parched int 1 run data get entity @e[tag=g_parched,limit=1] active_effects[{id:"minecraft:weakness"}].duration',
        'execute if data entity @e[tag=g_wsword,limit=1] active_effects[{id:"minecraft:wither"}] '
        'store result storage zcraft:a5 eff.wsword int 1 run data get entity @e[tag=g_wsword,limit=1] active_effects[{id:"minecraft:wither"}].duration',
        "execute store result storage zcraft:a5 eff.wbow_fire int 1 run data get entity @e[tag=g_wbow,limit=1] Fire",
        "data get storage zcraft:a5 eff",
    )
    eff = {k: int(v) for k, v in re.findall(r"\b(bogged|stray|parched|wsword|wbow_fire): (-?\d+)", out)}
    if len(eff) != 5:
        raise RuntimeError(out)

    # Daylight sunburn: bogged & stray burn; parched & wither_skeleton do not.
    console.command(
        "time set noon",
        'summon bogged 36.5 80 -8.5 {NoAI:1b,PersistenceRequired:1b,Tags:["sun_bogged"]}',
        'summon stray 36.5 80 -4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["sun_stray"]}',
        'summon parched 36.5 80 -0.5 {NoAI:1b,PersistenceRequired:1b,Tags:["sun_parched"]}',
        'summon wither_skeleton 36.5 80 3.5 {NoAI:1b,PersistenceRequired:1b,Tags:["sun_wither"]}',
    )
    burned = {name: False for name in ("bogged", "stray", "parched", "wither")}
    for _ in range(10):
        console.step(10)
        res = console.command(
            "data modify storage zcraft:a5 sun set value {bogged:0,stray:0,parched:0,wither:0}",
            *(f"execute store result storage zcraft:a5 sun.{n} int 1 run data get entity @e[tag=sun_{n},limit=1] Fire"
              for n in burned),
            "data get storage zcraft:a5 sun",
        )
        for k, v in re.findall(r"\b(bogged|stray|parched|wither): (-?\d+)", res):
            burned[k] |= int(v) > 0

    return [{
        "parched_weakness_immune": imm["parched_weak"],
        "wither_skeleton_wither_immune": imm["wither_wither"],
        "bogged_arrow_poison": 0 < eff["bogged"] <= 100,
        "stray_arrow_slowness": 450 < eff["stray"] <= 600,
        "parched_arrow_weakness": 450 < eff["parched"] <= 600,
        "wither_melee_wither": 0 < eff["wsword"] <= 200,
        "wither_bow_ignites": eff["wbow_fire"] > 0,
        "sunburn": burned,
    }]


def spider_scene(console):
    # Cobweb drop (spider & cave_spider ignore cobweb; zombie sticks) and poison immunity.
    console.command(
        "fill 0 79 -16 47 79 31 stone",
        "fill 3 81 3 5 81 5 cobweb",
        "fill 9 81 3 11 81 5 cobweb",
        "fill 15 81 3 17 81 5 cobweb",
        'summon spider 4.5 81.8 4.5 {PersistenceRequired:1b,Tags:["web_spider"]}',
        'summon cave_spider 10.5 81.8 4.5 {PersistenceRequired:1b,Tags:["web_cave"]}',
        'summon zombie 16.5 81.8 4.5 {PersistenceRequired:1b,Tags:["web_zombie"]}',
        "effect give @e[tag=web_spider] minecraft:poison 10 0",
        "effect give @e[tag=web_cave] minecraft:poison 10 0",
    )
    out = console.command(
        "data modify storage zcraft:a5 sp set value {spider_poison:0,cave_poison:0}",
        "execute if data entity @e[tag=web_spider,limit=1] active_effects[0] run data modify storage zcraft:a5 sp.spider_poison set value 1",
        "execute if data entity @e[tag=web_cave,limit=1] active_effects[0] run data modify storage zcraft:a5 sp.cave_poison set value 1",
        "data get storage zcraft:a5 sp",
    )
    immune = {k: int(v) == 0 for k, v in re.findall(r"\b(spider_poison|cave_poison): (\d+)", out)}
    if len(immune) != 2:
        raise RuntimeError(out)
    console.step(8)
    web_landed = {
        name: probe_position(console, f"web_{name}")[1] < 80.1
        for name in ("spider", "cave", "zombie")
    }

    # CaveSpider melee poison duration by difficulty (easy=0, normal=140, hard=300).
    poison = {}
    for i, diff in enumerate(("easy", "normal", "hard")):
        x = 6 + i * 10
        console.command(
            f"difficulty {diff}",
            f'summon cave_spider {x}.5 80 -6.5 {{PersistenceRequired:1b,Tags:["cs_{diff}"]}}',
            f'summon iron_golem {x + 1}.5 80 -6.5 {{NoAI:1b,PersistenceRequired:1b,Tags:["g_{diff}"]}}',
        )
        console.step(40)
        res = console.command(
            "data modify storage zcraft:a5 p set value {hp:100,dur:-1}",
            f"execute store result storage zcraft:a5 p.hp int 1 run data get entity @e[tag=g_{diff},limit=1] Health",
            f'execute if data entity @e[tag=g_{diff},limit=1] active_effects[{{id:"minecraft:poison"}}] '
            f'store result storage zcraft:a5 p.dur int 1 run data get entity @e[tag=g_{diff},limit=1] '
            f'active_effects[{{id:"minecraft:poison"}}].duration',
            "data get storage zcraft:a5 p",
        )
        vals = {k: int(v) for k, v in re.findall(r"\b(hp|dur): (-?\d+)", res)}
        if len(vals) != 2:
            raise RuntimeError(res)
        poison[diff] = {"hurt": vals["hp"] < 100, "poisoned": vals["dur"] > 0, "duration_gt_100": vals["dur"] > 100, "duration_gt_200": vals["dur"] > 200}

    # Mounted spider (isVehicle) does not start SpiderAttackGoal; unmounted spider attacks at midnight.
    console.command(
        "difficulty normal",
        'summon spider 6.5 80 14.5 {PersistenceRequired:1b,Tags:["s_mounted"],Passengers:[{id:"minecraft:pig",NoAI:1b}]}',
        'summon iron_golem 8.2 80 14.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_mounted"]}',
        'summon spider 16.5 80 14.5 {PersistenceRequired:1b,Tags:["s_free"]}',
        'summon iron_golem 18.2 80 14.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_free"]}',
    )
    console.step(40)
    res = console.command(
        "data modify storage zcraft:a5 m set value {mounted:0,free:0}",
        "execute store result storage zcraft:a5 m.mounted int 1 run data get entity @e[tag=g_mounted,limit=1] Health",
        "execute store result storage zcraft:a5 m.free int 1 run data get entity @e[tag=g_free,limit=1] Health",
        "data get storage zcraft:a5 m",
    )
    golem_hp = {k: int(v) for k, v in re.findall(r"\b(mounted|free): (\d+)", res)}
    if len(golem_hp) != 2:
        raise RuntimeError(res)

    # Wall climb toward iron golem on top of 2-high stone wall.
    console.command(
        "fill 28 80 11 28 81 17 stone",
        'summon iron_golem 28.5 82 14.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_climb"]}',
        'summon spider 26.5 80 14.5 {PersistenceRequired:1b,Tags:["s_climb"]}',
    )
    max_y = 80.0
    for _ in range(6):
        console.step(10)
        max_y = max(max_y, probe_position(console, "s_climb")[1])

    return [{
        "poison_immune": immune,
        "cobweb_landed": web_landed,
        "cave_spider_poison": poison,
        "mounted_golem_untouched": golem_hp["mounted"] == 100,
        "unmounted_golem_hurt": golem_hp["free"] < 100,
        "climbed_wall": max_y > 81.0,
    }]


def endermite_scene(console):
    # NoAI suppresses goals but does not pause Endermite.aiStep.
    console.command(
        'summon endermite 4.5 80 4.5 {NoAI:1b,Lifetime:2398,Tags:["aging"]}',
        'summon endermite 8.5 80 4.5 {NoAI:1b,Lifetime:2398,PersistenceRequired:1b,Tags:["paused"]}',
        'summon endermite 12.5 80 4.5 {NoAI:1b,Lifetime:2400,PersistenceRequired:1b,Tags:["expired"]}',
        'summon giant 28.5 80 4.5 {PersistenceRequired:1b,Tags:["giant_probe"]}',
        'summon cow 34.5 80 4.5 {NoAI:1b,Tags:["attacker"]}',
        "damage @e[tag=giant_probe,limit=1] 4 minecraft:generic by @e[tag=attacker,limit=1]")
    frames = []
    previous = 0
    for tick in (0, 1, 2, 3, 30):
        if tick:
            console.step(tick - previous)
        previous = tick
        out = console.command(
            "data modify storage zcraft:a5 life set value {aging:-1,paused:-1,expired:-1}",
            *(f"execute if entity @e[tag={name}] store result storage zcraft:a5 life.{name} int 1 run data get entity "
              f"@e[tag={name},limit=1] Lifetime" for name in ("aging", "paused", "expired")),
            "execute store result storage zcraft:a5 life.health int 1 run data get entity @e[tag=giant_probe,limit=1] Health",
            "data get storage zcraft:a5 life")
        life = {name: int(value) for name, value in re.findall(r"\b(aging|paused|expired|health): (-?\d+)", out)}
        if len(life) != 4:
            raise RuntimeError(out)
        x, _, z = probe_position(console, "giant_probe")
        frames.append({"tick": tick, **life, "giant_stationary": abs(x - 28.5) + abs(z - 4.5) < 1e-6})
    return frames


def parrot_scene(console):
    console.command(
        'summon parrot 4.5 80 4.5 {Owner:[I;1,2,3,4],Sitting:1b,Variant:3,Tags:["pet"]}',
        'summon parrot 28.5 90 4.5 {Owner:[I;1,2,3,4],Sitting:1b,Variant:4,Tags:["bird"]}',
    )
    frames = []
    for _ in range(10):
        console.step(1)
        frames.append({"ticks": 1, "height": round(probe_position(console, "bird")[1], 5)})
    console.step(90)
    pet = "data get entity @e[tag=pet,limit=1] "
    frames.append({"position": list(probe_position(console, "pet")),
                   "variant": int(re.search(r"entity data: (\d+)", console.command(pet + "Variant")).group(1)),
                   "owner": "[I; 1, 2, 3, 4]" in console.command(pet + "Owner"),
                   "sitting": "entity data: 1b" in console.command(pet + "Sitting")})
    return frames


def helper_scene(console):
    console.command("gamerule minecraft:mob_griefing true",
                    "fill 4 79 5 11 84 11 glass", "fill 5 80 6 10 83 10 air",
                    'summon sniffer 6.5 80 8.5 {InLove:600}',
                    'summon sniffer 9.5 80 8.5 {InLove:600}',
                    "setblock 21 80 8 note_block",
                    'summon allay 22.5 80 8.5 {DuplicationCooldown:40L,Inventory:[{id:"minecraft:apple",count:1}],Brain:{memories:{"minecraft:liked_noteblock":{value:{dimension:"minecraft:overworld",pos:[I;21,80,8]}},"minecraft:liked_noteblock_cooldown_ticks":{value:600}}}}',
                    # Glass keeps the golem in reach during its randomized idle period.
                    # It does not conduct redstone, so both lids remain usable.
                    "fill 36 80 7 36 81 7 glass", "fill 36 80 9 36 81 9 glass",
                    "setblock 35 81 8 glass", "setblock 37 81 8 glass",
                    'setblock 35 80 8 copper_chest{Items:[{Slot:0b,id:"minecraft:apple",count:20}]}',
                    'setblock 37 80 8 chest',
                    'summon copper_golem 36.5 80 8.5 {next_weather_age:1L}')
    def check(selector):
        return "[Server] MATCH" in console.command(f"execute if entity {selector} run say MATCH")
    frames = []
    last = 0
    # After one complete transfer for every spawn cooldown (60..99),
    # before even the earliest second pickup.
    for tick in (1, 50, 230):
        console.step(tick - last)
        last = tick
        out = console.command("data get block 35 80 8 Items", "data get block 37 80 8 Items")
        counts = [int(n) for n in re.findall(r"count: (\d+)", out)]
        if not counts:
            raise RuntimeError(out)
        frames.append(dict(tick=tick, source=counts[0], destination=sum(counts[1:]),
                           exposed=check('@e[type=copper_golem,nbt={weather_state:"exposed"}]'),
                           egg=check('@e[type=item,nbt={Item:{id:"minecraft:sniffer_egg"}}]'),
                           thrown=check('@e[type=item,nbt={Item:{id:"minecraft:apple"}}]'),
                           duplicate=check('@e[type=allay,nbt={DuplicationCooldown:0L}]')))
    return frames


def camel_scene(console):
    console.command(
        "fill 19 79 7 21 80 9 stone", "setblock 20 80 8 water",
        'summon camel 6.5 80 8.5 {Tags:["sit"],LastPoseTick:-1L}',
        'summon camel 20.5 80 8.5 {Tags:["wet"],LastPoseTick:-1L}',
        'summon camel 12.5 80 8.5 {Tags:["breed"],InLove:600}',
        'summon camel 14.5 80 8.5 {Tags:["breed"],InLove:600}',
        'summon camel_husk 30.5 80 8.5 {Tags:["husk_sit"],LastPoseTick:-1L}',
    )
    def pose_tick(tag):
        out = console.command(f"data get entity @e[tag={tag},limit=1] LastPoseTick")
        m = re.search(r"(-?\d+)L", out)
        if not m:
            raise RuntimeError(out)
        return int(m.group(1))
    def count(kind):
        out = console.command(
            "data modify storage zcraft:a8 c set value {n:0}",
            f"execute store result storage zcraft:a8 c.n int 1 if entity @e[type={kind}]",
            "data get storage zcraft:a8 c",
        )
        m = re.search(r"\bn: (\d+)", out)
        if not m:
            raise RuntimeError(out)
        return int(m.group(1))
    frames = []
    last = 0
    for tick in (1, 10, 150):
        console.step(tick - last)
        last = tick
        if tick == 10:
            console.command("damage @e[tag=sit,limit=1] 1",
                            "damage @e[tag=husk_sit,limit=1] 1")
        frames.append(dict(
            tick=tick,
            sit_sitting=pose_tick("sit") < 0,
            wet_sitting=pose_tick("wet") < 0,
            husk_sitting=pose_tick("husk_sit") < 0,
            camels=count("minecraft:camel"),
        ))
    return frames


def happy_ghast_scene(console):
    console.command(
        'summon happy_ghast 8.5 85 8.5 {Tags:["grow"],Age:-2}',
        'summon happy_ghast 20.5 85 8.5 {Tags:["still"],still_timeout:10}',
        'summon happy_ghast 32.5 192 8.5 {Tags:["heal"],Health:18.0f,still_timeout:100}',
    )
    def get_num(tag, field):
        out = console.command(f"data get entity @e[tag={tag},limit=1] {field}")
        m = re.search(r"entity data: (-?\d+(?:\.\d+)?)", out)
        if not m:
            raise RuntimeError(out)
        return float(m.group(1))
    frames = []
    last = 0
    for tick in (1, 2, 25, 45, 65, 75):
        console.step(tick - last)
        last = tick
        frames.append(dict(
            tick=tick,
            grow_baby=get_num("grow", "Age") < 0,
            still_timeout=int(get_num("still", "still_timeout")),
            heal_hp=int(round(get_num("heal", "Health"))),
        ))
    return frames


def piglins_scene(console):
    console.command(
        "gamerule minecraft:mob_griefing true",
        'summon piglin 6.5 80 8.5 {Tags:["conv_p"],TimeInOverworld:295}',
        'summon piglin_brute 12.5 80 8.5 {Tags:["conv_b"],TimeInOverworld:295}',
        'summon piglin 22.5 80 8.5 {Tags:["barter"],IsImmuneToZombification:1b,CanPickUpLoot:1b}',
        'summon item 22.5 80 8.5 {Item:{id:"minecraft:gold_ingot",count:1},PickupDelay:0s}',
        'summon piglin_brute 32.5 80 8.5 {Tags:["brute_f"],IsImmuneToZombification:1b}',
        'summon wither_skeleton 40.5 80 8.5 {Tags:["nem"],NoAI:1b}',
    )
    def count(sel):
        out = console.command(
            "data modify storage zcraft:a8 p set value {n:0}",
            f"execute store result storage zcraft:a8 p.n int 1 if entity {sel}",
            "data get storage zcraft:a8 p",
        )
        return int(re.search(r"\bn: (\d+)", out).group(1))
    def nem_hp():
        out = console.command("data get entity @e[tag=nem,limit=1] Health")
        m = re.search(r"entity data: (\d+(?:\.\d+)?)", out)
        return float(m.group(1)) if m else 0.0
    frames = []
    last = 0
    for tick in (1, 10, 90, 180):
        console.step(tick - last)
        last = tick
        frames.append(dict(
            tick=tick,
            zpiglins=count("@e[type=zombified_piglin]"),
            barter_items=count('@e[type=item,x=22.5,y=80,z=8.5,distance=..8,nbt=!{Item:{id:"minecraft:gold_ingot"}}]'),
            nem_hurt=nem_hp() < 20.0,
        ))
    return frames


def hoglins_scene(console):
    console.command(
        "setblock 20 79 -10 warped_nylium",
        "setblock 20 80 -10 warped_fungus",
        'summon hoglin 6.5 80 8.5 {Tags:["conv_h"],TimeInOverworld:295}',
        'summon hoglin 20.5 80 -10.5 {Tags:["rep_h"],IsImmuneToZombification:1b}',
        'summon zoglin 34.5 80 12.5 {Tags:["zog"]}',
        'summon zoglin 32.5 80 12.5 {Tags:["other_zog"],NoAI:1b}',
        'summon creeper 36.5 80 12.5 {Tags:["creeper"],NoAI:1b}',
        'summon cow 42.5 80 12.5 {Tags:["cow"],NoAI:1b}',
    )
    def count(sel):
        out = console.command(
            "data modify storage zcraft:a8 h set value {n:0}",
            f"execute store result storage zcraft:a8 h.n int 1 if entity {sel}",
            "data get storage zcraft:a8 h",
        )
        return int(re.search(r"\bn: (\d+)", out).group(1))
    def hp(tag):
        out = console.command(f"data get entity @e[tag={tag},limit=1] Health")
        m = re.search(r"entity data: (\d+(?:\.\d+)?)", out)
        return float(m.group(1)) if m else 0.0
    def rep_dist():
        pos = probe_position(console, "rep_h")
        return ((pos[0] - 20.5) ** 2 + (pos[2] + 10.5) ** 2) ** 0.5
    frames = []
    last = 0
    for tick in (1, 10, 90):
        console.step(tick - last)
        last = tick
        frames.append(dict(
            tick=tick,
            zoglins=count("@e[type=zoglin]"),
            rep_far=rep_dist() >= 4.5,
            cow_hurt=hp("cow") < 10.0,
            creeper_hurt=hp("creeper") < 20.0,
            other_zog_hurt=hp("other_zog") < 40.0,
        ))
    return frames


def goat_scene(console):
    console.command('summon cow 15.5 80 8.5 {NoAI:1b}',
                    'summon goat 8.5 80 8.5 {Brain:{memories:{"minecraft:ram_cooldown_ticks":{value:1},"minecraft:long_jump_cooling_down":{value:900}}}}')
    frames = []
    last = 0
    for tick in (20, 100):
        console.step(tick - last)
        last = tick
        out = console.command("data get entity @e[type=cow,limit=1] Health")
        frames.append(dict(tick=tick, health=float(re.search(r"entity data: ([0-9.]+)f", out).group(1))))
    return frames


def armadillo_scene(console):
    console.command("fill 6 79 6 10 82 10 stone", "fill 7 80 7 9 81 9 air",
                    'summon armadillo 8.5 80 8.5 {scute_time:2}',
                    'summon husk 9.5 80 8.5 {NoAI:1b}')
    frames = []
    last = 0
    for tick in (45, 105, 135):
        console.step(tick - last)
        last = tick
        out = console.command("data get entity @e[type=armadillo,limit=1] state")
        state = re.search(r'entity data: "([a-z]+)"', out).group(1)
        frames.append(dict(tick=tick, state=state))
        if tick == 45:
            console.command("tp @e[type=husk] 32 80 8")
    return frames


def fire_scene(console):
    console.command('summon blaze 6.5 80 6.5 {Tags:["probe"]}',
                    'summon ghast 36.5 83 6.5 {Tags:["probe"]}',
                    'attribute @e[type=ghast,limit=1] minecraft:flying_speed base set 0',
                    'summon iron_golem 6.5 80 21.5 {Tags:["victim"],NoAI:1b}',
                    'summon iron_golem 36.5 83 21.5 {Tags:["victim"],NoAI:1b}',
                    'zfire start')
    console.step(100)
    out = console.command("zfire")
    frames = [dict(mob=mob, tick=int(tick)) for mob, tick in re.findall(r"LAUNCH (blaze|ghast) (\d+)", out)]
    if len(frames) != 5:
        raise RuntimeError(out)
    return sorted(frames, key=lambda f: f["tick"])


def hunter_scene(console):
    kinds = ("axolotl", "nautilus", "zombie_nautilus")
    for x, kind in zip((8, 22, 36), kinds):
        console.command(f"fill {x-1} 79 7 {x+1} 81 9 glass", f"setblock {x} 80 8 water",
                        f"summon {kind} {x}.5 80 8.5",
                        f'summon squid {x}.5 80 8.5 {{Tags:["prey_{kind}"],NoAI:1b}}')
    frames = []
    last = 0
    for tick in (1, 45, 65):
        if tick == 65:
            for kind in kinds[1:]:
                console.command(f"damage @e[type={kind},limit=1] 1 minecraft:mob_attack by @e[tag=prey_{kind},limit=1]")
        console.step(tick - last)
        last = tick
        frame = {"tick": tick}
        for kind in kinds:
            out = console.command(f"data get entity @e[tag=prey_{kind},limit=1] Health")
            frame[kind] = float(re.search(r"entity data: ([0-9.]+)f", out).group(1))
        # The two independently phased sensors vary the first attack tick.
        frame["hunting"] = frame.pop("axolotl") < 10
        frames.append(frame)
    return frames


def frog_scene(console):
    console.command("fill 6 79 6 10 83 10 glass", "fill 7 80 7 9 82 9 water",
                    'summon tadpole 8.5 80 8.5 {Age:23998}',
                    "fill 21 79 6 25 82 10 stone", "fill 22 80 7 24 81 9 air",
                    'summon frog 22.5 80 8.5 {Tags:["mate"],InLove:600}',
                    'summon frog 23.5 80 8.5 {Tags:["mate"],InLove:600}')
    def check(selector):
        return "[Server] MATCH" in console.command(f"execute if entity {selector} run say MATCH")
    frames = []
    last = 0
    for tick in (1, 2, 50, 150):
        console.step(tick - last)
        last = tick
        frames.append(dict(tick=tick, tadpole=check("@e[type=tadpole]"),
                           converted=check("@e[type=frog,tag=!mate,nbt={PersistenceRequired:1b}]"),
                           paired=check("@e[tag=mate,nbt={InLove:0}]")))
    return frames


def turtle_scene(console):
    console.command("setblock 8 78 8 stone", "setblock 8 79 8 sand",
                    'summon turtle 8.5 80 8.5 {Tags:["nest"],has_egg:1b,home_pos:[I;8,80,8],Age:6000}',
                    'attribute @e[tag=nest,limit=1] minecraft:movement_speed base set 0',
                    'summon turtle 20.5 80 8.5 {Tags:["young"],Age:-2}')
    frames = []
    last = 0
    for tick in (1, 2, 200, 201, 205):
        console.step(tick - last)
        last = tick
        def number(tag, key):
            return int(re.search(r"entity data: (-?\d+)", console.command(
                f"data get entity @e[tag={tag},limit=1] {key}")).group(1))
        frames.append(dict(tick=tick, carrying=number("nest", "has_egg"),
                           age=number("young", "Age"), nest="[Server] NEST" in console.command(
                               "execute if block 8 80 8 turtle_egg run say NEST")))
    return frames


def guardian_scene(console):
    for x, kind in [(7, "guardian"), (32, "elder_guardian")]:
        console.command(f"fill {x-2} 79 6 {x+2} 83 18 stone",
                        f"fill {x-1} 80 7 {x+1} 82 17 water",
                        f'summon squid {x}.5 80 16.5 {{Tags:["prey{x}"],NoAI:1b}}',
                        f'summon {kind} {x}.5 80 8.5 {{PersistenceRequired:1b}}')
    def health(x):
        out = console.command(f"data get entity @e[tag=prey{x},limit=1] Health")
        return int(re.search(r"entity data: (\d+)", out).group(1))
    frames = []
    for tick in (65, 130):
        console.step(65)
        frames.append(dict(tick=tick, normal=health(7), elder=health(32)))
    return frames


def marine_scene(console):
    for x, kind, tag in [(6, "squid", "normal"), (12, "glow_squid", "glow"), (18, "dolphin", "wet")]:
        console.command(f"fill {x-1} 79 7 {x+1} 81 9 glass", f"setblock {x} 80 8 water",
                        f'summon {kind} {x}.5 80 8.5 {{Tags:["{tag}"],PersistenceRequired:1b}}')
    console.command("weather clear", "fill 24 79 7 26 81 9 glass hollow",
                    'summon dolphin 25.5 80 8.5 {Tags:["dry"],PersistenceRequired:1b}',
                    'summon pig 14.5 80 8.5 {Tags:["source"],NoAI:1b}',
                    *(f"damage @e[tag={tag},limit=1] 1 mob_attack by @e[tag=source,limit=1]"
                      for tag in ("normal", "glow")))
    def read(tag, field):
        out = console.command(f"data get entity @e[tag={tag},limit=1] {field}")
        return int(re.search(r"entity data: (-?\d+)", out).group(1))
    frames = []
    last = 0
    for tick in (1, 50, 99, 100):
        console.step(tick - last)
        last = tick
        frames.append(dict(tick=tick, dark=read("glow", "DarkTicksRemaining"),
                           squid=read("normal", "Health"), air=read("wet", "Air"),
                           wet=read("wet", "Moistness"), dry=read("dry", "Moistness")))
    return frames


def school_scene(console):
    kinds = ("cod", "salmon", "tropical_fish")
    for i, kind in enumerate(kinds):
        x = 6 + i * 4
        console.command(f"fill {x-1} 79 7 {x+1} 81 13 stone",
                        f"fill {x} 80 8 {x} 80 12 water",
                        *(f'summon {kind} {x}.5 80 {z}.5 {{Tags:["probe"],PersistenceRequired:1b}}'
                          for z in (8, 10, 12)))
    frames = []
    last = 0
    for tick in (100, 240, 480):
        while last < tick:
            count = min(tick - last, 120)
            console.step(count)
            last += count
        out = console.command("zschool remove" if tick == 240 else "zschool")
        rows = re.findall(r"SCHOOL (\w+) (\d+) (\d+) (\d+)", out)
        if {row[0] for row in rows} != set(kinds):
            raise RuntimeError(out)
        frames.append({"tick": tick, "schools": {kind: sorted([int(cap), int(size), int(follows)]
                       for name, cap, size, follows in rows if kind == name) for kind in kinds}})
    return frames


def puffer_scene(console):
    # An opaque wall separates the threat from the fish. Puffing ignores sight.
    console.command("fill 7 79 7 9 81 9 stone", "setblock 8 80 8 water",
                    'summon pufferfish 8.5 80 8.5 {Tags:["probe"],PersistenceRequired:1b}',
                    'summon pig 10.5 80 8.5 {NoAI:1b,Tags:["threat"]}')
    frames = []
    last = 0
    for tick in (1, 3, 40, 41, 42, 44, 104, 106, 108, 144, 146, 148):
        console.step(tick - last)
        last = tick
        out = console.command("data get entity @e[tag=probe,limit=1] PuffState")
        frames.append({"tick": tick, "puff": int(re.search(r"entity data: (\d+)", out).group(1))})
        if tick == 44:
            console.command("tp @e[tag=threat] 20.5 80 8.5")
    return frames


def bee_scene(console):
    console.command("time set noon", "weather clear",
                    "setblock 8 80 8 beehive[facing=south]",
                    'summon bee 8.5 80 9.5 {HasNectar:1b,hive_pos:[I;8,80,8],Tags:["return"]}',
                    "fill 10 79 7 12 81 9 glass hollow",
                    "setblock 10 80 8 beehive[facing=east]",
                    'summon bee 11.5 80 8.5 {HasNectar:1b,hive_pos:[I;10,80,8],CannotEnterHiveTicks:200,Tags:["wait"]}',
                    'summon bee 30.5 80 8.5 {InLove:600,Tags:["parent"]}',
                    'summon bee 31.5 80 8.5 {InLove:600,Tags:["parent"]}')
    console.step(100)

    def data(query):
        return re.search(r"entity data: (.+)", console.command("data get entity " + query)).group(1).strip()

    return [{"entered": "[Server] IN" in console.command("execute unless entity @e[tag=return] run say IN"),
             "waiting": int(data("@e[tag=wait,limit=1] CannotEnterHiveTicks")),
             "nectar": data("@e[tag=wait,limit=1] HasNectar") == "1b",
             "child": int(data("@e[type=bee,tag=!parent,tag=!wait,tag=!return,limit=1] Age")) < 0}]


def equine_scene(console):
    console.command(
        'summon horse 4.5 80 4.5 {Tame:1b,Temper:65,InLove:600}',
        'summon donkey 6.5 80 4.5 {Tame:1b,InLove:600}',
        'summon llama 28.5 80 4.5 {Tame:1b,InLove:600,Tags:["parent"]}',
        'summon llama 30.5 80 4.5 {Tame:1b,InLove:600,Tags:["parent"]}',
        'summon trader_llama 22.5 80 20.5 {Tame:1b,Temper:18}',
        'summon zombie_horse 38.5 80 4.5 {Tame:1b,Temper:25}',
        'summon skeleton_horse 40.5 80 4.5 {SkeletonTrap:1b,SkeletonTrapTime:123}',
        'summon rabbit 3.5 80 23.5 {InLove:600,Tags:["parent"]}',
        'summon rabbit 5.5 80 23.5 {InLove:600,Tags:["parent"]}',
        'summon polar_bear 36.5 80 23.5',
        'summon fox 37.5 80 23.5 {NoAI:1b}')

    def field(kind, key):
        out = console.command(f"data get entity @e[type={kind},limit=1] {key}")
        return re.search(r"entity data: (.+)", out).group(1).strip()

    console.step(100)
    frame = {kind: int(field(kind, "Temper")) for kind in ("horse", "trader_llama", "zombie_horse")}
    for kind in ("rabbit", "llama", "mule"):
        frame[kind] = int(field(kind + ",tag=!parent", "Age")) < 0
    frame["donkey"] = int(field("donkey", "Age")) > 0
    frame["skeleton_horse"] = int(field("skeleton_horse", "SkeletonTrapTime"))
    frame["polar_bear"] = "[Server] DEAD" in console.command("execute unless entity @e[type=fox] run say DEAD")
    return [frame]


def fox_scene(console):
    console.command(
        'summon fox 4.5 80 4.5 {NoAI:1b,Type:"snow",Sleeping:1b,Trusted:[[I;1,2,3,4],[I;5,6,7,8],[I;9,10,11,12]],Tags:["saved"]}',
        'summon fox 25.5 80 4.5 {Type:"snow",InLove:600,Tags:["parent"]}',
        'summon fox 27.5 80 4.5 {Type:"snow",InLove:600,Tags:["parent"]}')
    console.step(100)

    def field(selector, key):
        out = console.command(f"data get entity @e[{selector},limit=1] {key}")
        return re.search(r"entity data: (.+)", out).group(1).strip('"')

    trusted = re.findall(r"\[I;([^\]]+)\]", field("tag=saved", "Trusted"))
    frame = {"variant": field("tag=saved", "Type"),
             "sleeping": field("tag=saved", "Sleeping") == "1b",
             "trusted": [[int(n) for n in group.split(",")] for group in trusted],
             "child_variant": field("type=fox,tag=!saved,tag=!parent", "Type"),
             "parent_on_cooldown": int(field("tag=parent", "Age")) > 0}
    console.command("time set noon", "weather clear",
                    "fill 7 80 7 9 82 9 dirt hollow",
                    'summon fox 8.5 81 8.5 {Tags:["sheltered"]}')
    console.step(200)
    frame["sleeps_in_dark_dirt_cell"] = field("tag=sheltered", "Sleeping") == "1b"
    console.command("setblock 8 82 8 glowstone")
    console.step(200)
    frame["sleeps_under_cover"] = field("tag=sheltered", "Sleeping") == "1b"
    console.command('summon chicken 11.5 81 8.5 {NoAI:1b}')
    console.step(10)
    frame["wakes_near_chicken"] = field("tag=sheltered", "Sleeping") == "0b"
    return [frame]


def strider_scene(console):
    console.command("weather clear", "fill 3 78 3 11 78 11 dirt",
                    "fill 4 79 4 10 79 10 lava",
                    'summon strider 7.5 80 7.5 {PersistenceRequired:1b,Tags:["hot"]}',
                    'summon strider 28.5 80 4.5 {PersistenceRequired:1b,Tags:["cold"]}')
    console.step(12)

    def value(tag, command):
        target = f"@e[tag={tag},limit=1]"
        out = console.command(
            "execute store result storage zcraft:a6 probe.value int 1 run " + command.format(target),
            "data get storage zcraft:a6 probe")
        return int(re.search(r"value: (-?\d+)", out).group(1))

    speed = "attribute {} minecraft:movement_speed get 1000000"
    frame = {"hot_speed": round(value("hot", speed) / 1000000, 4),
             "cold_speed": round(value("cold", speed) / 1000000, 4),
             "surface": value("hot", "data get entity {} Pos[1] 100") / 100}
    console.command('summon strider 14.5 80 7.5 {PersistenceRequired:1b,Tags:["shore"]}')
    console.step(40)
    start = probe_position(console, "shore")[0]
    console.step(40)
    frame["walk_distance_40_80"] = round(start - probe_position(console, "shore")[0], 4)
    console.step(160)
    frame["returned_to_lava"] = (value("shore", "data get entity {} Pos[1] 100") == 7950
                                 and round(value("shore", speed) / 1000000, 4) == frame["hot_speed"])
    return [frame]


def panda_scene(console):
    console.command(
        'summon panda 4.5 80 4.5 {NoAI:1b,MainGene:"lazy",HiddenGene:"weak",Tags:["pet"]}',
        'summon panda 28.5 80 4.5 {NoAI:1b,MainGene:"aggressive",HiddenGene:"normal",Tags:["other"]}')
    console.step(100)
    frames = []
    for tag in ("pet", "other"):
        entity = f"@e[tag={tag},limit=1] "
        main = re.search(r'entity data: "?([a-z_]+)', console.command("data get entity " + entity + "MainGene")).group(1)
        hidden = re.search(r'entity data: "?([a-z_]+)', console.command("data get entity " + entity + "HiddenGene")).group(1)
        frames.append({"position": list(probe_position(console, tag)), "main": main, "hidden": hidden})
    return frames


def wolf_scene(console):
    console.command(
        'summon wolf 4.5 80 4.5 {PersistenceRequired:1b}',
        'summon sheep 5.5 80 4.5 {NoAI:1b,Tags:["prey"]}',
        'summon wolf 28.5 80 4.5 {Owner:[I;1,2,3,4],Sitting:1b,Tags:["pet"]}',
        'summon sheep 29.5 80 4.5 {NoAI:1b,Tags:["safe"]}',
        'summon wolf 4.5 80 26.5 {PersistenceRequired:1b}',
        'summon skeleton 5.5 80 26.5 {NoAI:1b,Tags:["enemy"]}',
        'summon wolf 28.5 80 26.5 {PersistenceRequired:1b}',
        'summon turtle 29.5 80 26.5 {Age:-24000,NoAI:1b,Tags:["baby"]}',
    )
    console.step(100)
    return [{"sheep_hurt": prey_hurt(console, "prey", 8), "pet_sheep_hurt": prey_hurt(console, "safe", 8),
             "skeleton_hurt": prey_hurt(console, "enemy", 20), "turtle_hurt": prey_hurt(console, "baby", 30),
             "position": list(probe_position(console, "pet"))}]


def prey_hurt(console, tag, health):
    raw = console.command(f"execute unless entity @e[tag={tag}] run say GONE")
    if "[Server] GONE" in raw:
        return True
    raw = console.command(f"data get entity @e[tag={tag},limit=1] Health")
    return float(re.search(r"entity data: ([.0-9]+)", raw).group(1)) < health


def cat_scene(console):
    console.command(
        'summon cat 4.5 80 4.5 {PersistenceRequired:1b,Tags:["stray"]}',
        'summon rabbit 5.5 80 4.5 {NoAI:1b,Tags:["rabbit"]}',
        'summon cat 28.5 80 4.5 {Owner:[I;1,2,3,4],Sitting:1b,Tags:["pet"]}',
        'summon rabbit 29.5 80 4.5 {NoAI:1b,Tags:["safe"]}',
        'summon cat 4.5 80 26.5 {PersistenceRequired:1b,Tags:["hunter"]}',
        'summon turtle 5.5 80 26.5 {Age:-24000,NoAI:1b,Tags:["baby"]}',
    )
    console.step(100)

    owner = console.command("data get entity @e[tag=pet,limit=1] Owner")
    sitting = console.command("data get entity @e[tag=pet,limit=1] Sitting")
    return [{"rabbit_hurt": prey_hurt(console, "rabbit", 3), "turtle_hurt": prey_hurt(console, "baby", 30),
             "pet_rabbit_hurt": prey_hurt(console, "safe", 3), "owner": "[I; 1, 2, 3, 4]" in owner,
             "sitting": "entity data: 1b" in sitting, "position": list(probe_position(console, "pet"))}]


def ocelot_scene(console):
    console.command(
        'summon ocelot 4.5 80 4.5 {Trusting:1b,PersistenceRequired:1b,Tags:["hunter"]}',
        'summon chicken 5.5 80 4.5 {NoAI:1b,Tags:["prey"]}',
        'summon ocelot 28.5 80 4.5 {PersistenceRequired:1b,Tags:["wild"]}',
        'summon turtle 29.5 80 4.5 {Age:-24000,NoAI:1b,Tags:["hatchling"]}',
        'summon ocelot 8.5 80 26.5 {Trusting:1b,InLove:600,Tags:["mother"]}',
        'summon ocelot 9.5 80 26.5 {Trusting:1b,InLove:600,Tags:["father"]}',
    )
    def value(tag, key):
        raw = console.command(f"data get entity @e[tag={tag},limit=1] {key}")
        match = re.search(r"entity data: ([-.0-9]+)", raw)
        if not match:
            raise RuntimeError(raw)
        return float(match.group(1))

    frame = {"trusted": int(value("hunter", "Trusting")), "wild": int(value("wild", "Trusting"))}
    console.step(100)
    for key, tag, health in (("chicken", "prey", 4), ("turtle", "hatchling", 30)):
        raw = console.command(f"execute unless entity @e[tag={tag}] run say GONE")
        frame[key] = "[Server] GONE" in raw or value(tag, "Health") < health
    frame["bred"] = value("mother", "Age") > 0 and value("father", "Age") > 0
    return [frame]


def bat_scene(console):
    console.command(
        "fill 3 83 3 13 83 5 stone",
        "setblock 16 83 4 slime_block",
        "setblock 20 83 4 glowstone",
        'summon bat 16.5 82.5 4.5 {BatFlags:1b,Tags:["slime_roof"]}',
        'summon bat 20.5 82.5 4.5 {BatFlags:1b,Tags:["glow_roof"]}',
        'summon bat 4.5 82.5 4.5 {BatFlags:1b,Tags:["hanger"]}',
        'summon bat 8.5 82.5 4.5 {BatFlags:1b,Tags:["injured"]}',
        'summon bat 12.5 82.5 4.5 {NoAI:1b,BatFlags:1b,Tags:["frozen"]}',
    )

    def flags(tag):
        raw = console.command(f"data get entity @e[tag={tag},limit=1] BatFlags")
        return int(re.search(r"entity data: (-?\d+)", raw).group(1))

    console.step(1)
    frame = {"rest": flags("hanger"), "y": round(probe_position(console, "hanger")[1], 5)}
    frame["slime_roof"] = flags("slime_roof")
    frame["glow_roof"] = flags("glow_roof")
    console.command("damage @e[tag=injured,limit=1] 1 minecraft:generic",
                    "fill 3 83 3 13 83 5 air")
    frame["damage"] = flags("injured")
    console.step(1)
    frame["uncovered"] = flags("hanger")
    frame["no_ai"] = flags("frozen")
    console.step(20)
    x, _, z = probe_position(console, "hanger")
    frame["flew"] = (x, z) != (4.5, 4.5)
    return [frame]


def witch_scene(console):
    console.command("time set midnight", "difficulty normal")
    # Sealed 1x1 water column; idle Witch should drink water breathing.
    console.command(
        "fill 3 80 3 5 83 5 stone",
        "fill 4 80 4 4 82 4 water",
        'summon witch 4.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["w_drink"]}',
    )
    witch = "@e[tag=w_drink,limit=1]"

    def drinking():
        return "minecraft:potion" in console.command(f"data get entity {witch} equipment.mainhand")

    for _ in range(160):
        console.step(1)
        if drinking():
            break
    else:
        raise RuntimeError("Submerged witch did not equip a potion")
    speed = console.command(
        f"execute store result storage zcraft:a5 drink.speed int 1 run attribute {witch} minecraft:movement_speed get 100",
        "data get storage zcraft:a5 drink")
    console.step(32)
    holding_after_32 = drinking()
    console.step(1)
    holding_after_33 = drinking()
    effects = console.command(f"data get entity {witch} active_effects")
    drinks_water_breathing = "water_breathing" in effects

    def air():
        data = console.command(f"data get entity {witch} Air")
        return int(re.search(r"entity data: (-?\d+)", data).group(1))

    before = air()
    console.step(5)
    air_change = air() - before

    # Witch magic damage resistance (15%) and no self damage source.
    console.command(
        'summon witch 16.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["w_resist"]}',
    )
    console.command("damage @e[tag=w_resist,limit=1] 10 minecraft:magic")
    hp_out = console.command("data get entity @e[tag=w_resist,limit=1] Health")
    magic_hp = float(re.search(r"entity data: ([0-9.]+)f", hp_out).group(1))
    speed_out = console.command(
        "attribute @e[tag=w_resist,limit=1] minecraft:movement_speed get")
    return [{
        "drinks_water_breathing": drinks_water_breathing,
        "holding_after_32": holding_after_32,
        "holding_after_33": holding_after_33,
        "air_change": air_change,
        "drinking_speed": int(re.search(r"speed: (\d+)", speed).group(1)) / 100,
        "magic_resistance_15pct": abs(magic_hp - 24.5) < 1e-4,
        "movement_speed_matches": "0.25" in speed_out,
    }]


def phantom_scene(console):
    # NBT anchor/size/burn flag and size-scaled attack damage attribute.
    console.command(
        "time set midnight",
        'summon phantom 8.5 95 8.5 {PersistenceRequired:1b,Tags:["ph_nbt"],size:2,'
        'anchor_pos:[I;8,95,8],Paper.ShouldBurnInDay:0b}',
    )
    console.step(1)
    size_out = console.command("data get entity @e[tag=ph_nbt,limit=1] size")
    anchor_out = console.command("data get entity @e[tag=ph_nbt,limit=1] anchor_pos")
    burn_out = console.command(
        'data get entity @e[tag=ph_nbt,limit=1] "Paper.ShouldBurnInDay"')
    attack_out = console.command(
        "attribute @e[tag=ph_nbt,limit=1] minecraft:attack_damage get")
    console.command("kill @e[tag=ph_nbt]")

    # Circling from an explicit anchor stays airborne and moves horizontally.
    console.command(
        'summon phantom 8.5 92.5 8.5 {PersistenceRequired:1b,Tags:["ph_circle"],'
        'size:0,anchor_pos:[I;8,95,8],Paper.ShouldBurnInDay:0b}',
    )
    x0, y0, z0 = probe_position(console, "ph_circle")
    console.step(40)
    x1, y1, z1 = probe_position(console, "ph_circle")
    circle_moves = (x1 - x0)**2 + (z1 - z0)**2 > 0.25 and y1 > 85.0
    console.command("kill @e[tag=ph_circle]")

    # Paper.ShouldBurnInDay=false blocks daylight ignition; default burns.
    console.command(
        "time set noon",
        'summon phantom 24.5 95 8.5 {PersistenceRequired:1b,Tags:["ph_dark"],'
        'anchor_pos:[I;24,95,8],Paper.ShouldBurnInDay:0b}',
        'summon phantom 32.5 95 8.5 {PersistenceRequired:1b,Tags:["ph_burn"],'
        'anchor_pos:[I;32,95,8]}',
    )
    console.step(120)
    dark_hp = float(re.search(
        r"entity data: ([0-9.]+)f",
        console.command("data get entity @e[tag=ph_dark,limit=1] Health"),
    ).group(1))
    burn_hp = float(re.search(
        r"entity data: ([0-9.]+)f",
        console.command("data get entity @e[tag=ph_burn,limit=1] Health"),
    ).group(1))
    return [{
        "size_nbt": "2" in size_out,
        "anchor_nbt": "95" in anchor_out and "8" in anchor_out,
        "should_burn_flag": "0b" in burn_out,
        "attack_damage_size_scaled": "8.0" in attack_out or "8" in attack_out,
        "circle_moves": circle_moves,
        "dark_stays_unburned": dark_hp == 20.0,
        "default_burns_in_day": burn_hp < 20.0,
    }]


def cube_scene(console):
    def read_health(tag):
        out = console.command(f"data get entity @e[tag={tag},limit=1] Health")
        m = re.search(r"entity data: ([0-9.]+)f", out)
        return float(m.group(1)) if m else 0.0

    def read_size(tag):
        out = console.command(f"data get entity @e[tag={tag},limit=1] Size")
        m = re.search(r"entity data: (-?\d+)", out)
        return int(m.group(1)) if m else None

    def clear_cubes():
        console.command("kill @e[type=slime]", "kill @e[type=magma_cube]")
        console.step(25)
        console.command("kill @e[type=slime]", "kill @e[type=magma_cube]")

    # Part 1: size scaling health (Size NBT stores actual size - 1).
    console.command(
        'summon slime 4.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Size:2,Tags:["s3"]}',
        'summon slime 8.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Size:0,Tags:["s1"]}',
        'summon magma_cube 12.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Size:2,Tags:["m3"]}',
    )
    console.step(1)
    s3_hp, s1_hp, m3_hp = read_health("s3"), read_health("s1"), read_health("m3")
    size_health = s3_hp == 9.0 and s1_hp == 1.0 and m3_hp == 9.0
    nbt_sizes = read_size("s3") == 2 and read_size("s1") == 0 and read_size("m3") == 2
    clear_cubes()

    # Part 2: Iron Golem targeting and contact damage; slime tiny cannot deal damage,
    # magma cube tiny can.
    console.command(
        'summon slime 4.5 80 4.5 {PersistenceRequired:1b,Size:2,Tags:["s_hit"]}',
        'summon iron_golem 5.0 80 4.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_s"]}',
        'summon slime 4.5 80 9.5 {PersistenceRequired:1b,Size:0,Tags:["s_tiny"]}',
        'summon iron_golem 5.0 80 9.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_tiny"]}',
        'summon magma_cube 4.5 80 14.5 {PersistenceRequired:1b,Size:0,Tags:["m_tiny"]}',
        'summon iron_golem 5.0 80 14.5 {NoAI:1b,PersistenceRequired:1b,Tags:["g_m"]}',
    )
    console.step(40)
    slime_hits_golem = read_health("g_s") < 100.0
    tiny_slime_spares_golem = read_health("g_tiny") == 100.0
    magma_hits_golem = read_health("g_m") < 100.0
    clear_cubes()
    console.command("kill @e[type=iron_golem]")

    # Part 3: split-on-death at half size, around parent, 2..4 children.
    console.command(
        'summon slime 20.5 80 14.5 {NoAI:1b,PersistenceRequired:1b,Size:2,Tags:["split"]}'
    )
    console.step(1)
    console.command("damage @e[tag=split,limit=1] 100 minecraft:generic")
    console.step(25)
    child_check = console.command(
        "data modify storage zcraft:a5 cube set value {n:0,size0:0,size2:0}",
        "execute store result storage zcraft:a5 cube.n int 1 run execute if entity @e[type=slime]",
        "execute if entity @e[type=slime,nbt={Size:0}] run data modify storage zcraft:a5 cube.size0 set value 1",
        "execute if entity @e[type=slime,nbt={Size:2}] run data modify storage zcraft:a5 cube.size2 set value 1",
        "data get storage zcraft:a5 cube",
    )
    vals = {k: int(v) for k, v in re.findall(r"\b(n|size0|size2): (-?\d+)", child_check)}
    split_ok = (
        2 <= vals.get("n", 0) <= 4
        and vals.get("size0") == 1
        and vals.get("size2", 0) == 0
    )
    clear_cubes()

    # Part 4: MagmaCube fall/lava immunity, slime lava burn, magma lava buoyancy.
    console.command(
        'summon magma_cube 4.5 90 20.5 {PersistenceRequired:1b,Size:0,Tags:["m_fall"]}',
        'summon slime 10.5 90 20.5 {PersistenceRequired:1b,Size:0,Tags:["s_fall"]}',
    )
    console.step(80)
    magma_fall_immune = read_health("m_fall") == 1.0
    slime_fall_hurt = read_health("s_fall") < 1.0
    clear_cubes()

    console.command(
        "fill 14 80 24 18 83 28 lava",
        'summon magma_cube 16.5 80 26.5 {NoAI:1b,PersistenceRequired:1b,Size:2,Tags:["m_lava"]}',
        'summon slime 31.5 80 26.5 {NoAI:1b,PersistenceRequired:1b,Size:2,Tags:["s_lava"]}',
        "fill 30 80 24 33 82 29 lava",
    )
    console.step(40)
    magma_lava_immune = read_health("m_lava") == 9.0
    slime_lava_hurt = read_health("s_lava") < 9.0
    clear_cubes()
    console.command("fill 14 80 24 18 83 28 air", "fill 30 80 24 33 82 29 air")

    console.command(
        "fill 20 80 24 24 82 28 lava",
        'summon magma_cube 22.5 80 26.5 {PersistenceRequired:1b,Size:0,Tags:["m_float"]}',
    )
    max_y = 80.0
    for _ in range(8):
        console.step(10)
        _, max_y_next, _ = probe_position(console, "m_float")
        max_y = max(max_y, max_y_next)
    magma_lava_buoyant = max_y > 80.25
    magma_lava_buoyant_hp = read_health("m_float") == 1.0

    return [{
        "size_health": size_health,
        "nbt_sizes": nbt_sizes,
        "slime_hits_golem": slime_hits_golem,
        "tiny_slime_spares_golem": tiny_slime_spares_golem,
        "magma_hits_golem": magma_hits_golem,
        "split_ok": split_ok,
        "magma_fall_immune": magma_fall_immune,
        "slime_fall_hurt": slime_fall_hurt,
        "magma_lava_immune": magma_lava_immune,
        "slime_lava_hurt": slime_lava_hurt,
        "magma_lava_buoyant": magma_lava_buoyant,
        "magma_lava_buoyant_hp": magma_lava_buoyant_hp,
    }]


def sulfur_scene(console):
    def read_health(tag):
        out = console.command(f"data get entity @e[tag={tag},limit=1] Health")
        m = re.search(r"entity data: ([0-9.]+)f", out)
        return float(m.group(1)) if m else None

    def read_entity_int(tag, field):
        out = console.command(f"data get entity @e[tag={tag},limit=1] {field}")
        m = re.search(r"entity data: (-?\d+)", out)
        return int(m.group(1)) if m else None

    def read_health_any():
        out = console.command("data get entity @e[type=sulfur_cube,limit=1] Health")
        m = re.search(r"entity data: ([0-9.]+)f", out)
        return float(m.group(1)) if m else None

    def read_int_any(field):
        out = console.command(f"data get entity @e[type=sulfur_cube,limit=1] {field}")
        m = re.search(r"entity data: (-?\d+)", out)
        return int(m.group(1)) if m else None

    def clear_sulfur():
        console.command(
            "kill @e[type=sulfur_cube]",
            "kill @e[type=item]",
            "kill @e[type=item]",
        )
        console.step(10)
        console.command("kill @e[type=sulfur_cube]", "kill @e[type=item]")

    console.command("gamerule minecraft:mob_griefing true")

    # Part 1: size/health and baby state.
    console.command(
        'summon sulfur_cube 4.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Size:1,Tags:["su2"]}',
        'summon sulfur_cube 8.5 80 4.5 {NoAI:1b,PersistenceRequired:1b,Size:0,Age:-24000,Tags:["su1"]}',
    )
    console.step(1)
    su2_hp = read_health("su2")
    su1_hp = read_health("su1")
    size_health = su2_hp == 8.0 and su1_hp == 4.0
    nbt_sizes = (
        read_entity_int("su2", "Size") == 1
        and read_entity_int("su1", "Size") == 0
    )
    clear_sulfur()

    # Part 2: dropped item search/looting sets BODY equipment and removes the stack.
    console.command(
        'summon sulfur_cube 12.5 80 4.5 {PersistenceRequired:1b,Size:1,Tags:["su_eat"]}',
        'summon item 12.5 80 4.9 {Item:{id:"minecraft:dirt",count:1},PickupDelay:0s,Tags:["su_item"]}',
    )
    console.step(10)
    equipment = console.command("data get entity @e[tag=su_eat,limit=1] equipment")
    item_left = "su_item" in console.command("execute if entity @e[tag=su_item,limit=1] run say LEFT")
    ate_item = "minecraft:dirt" in equipment and not item_left
    clear_sulfur()

    # Part 3: redstone primes explosive TNT body, then explodes and breaks blocks.
    console.command(
        "setblock 19 80 4 redstone_block",
        "setblock 21 80 4 dirt",
        'summon sulfur_cube 20.5 80 4.5 {PersistenceRequired:1b,Size:1,'
        'equipment:{body:{id:"minecraft:tnt",count:1}},Tags:["su_tnt"]}',
    )
    console.step(20)
    fuse = read_entity_int("su_tnt", "fuse")
    tnt_hp = read_health("su_tnt")
    primed = fuse is not None and 1 <= fuse <= 120 and tnt_hp == 8.0
    console.step(130)
    gone = "No entity was found" in console.command("data get entity @e[tag=su_tnt,limit=1] Health")
    broken = "AIR_MARKER" in console.command("execute if block 21 80 4 minecraft:air run say AIR_MARKER")
    exploded_ok = gone and broken
    clear_sulfur()
    console.command("setblock 19 80 4 air", "setblock 21 80 4 air")

    # Part 4: tnt_explodes=false blocks priming.
    console.command(
        "gamerule minecraft:tnt_explodes false",
        "setblock 28 80 4 redstone_block",
        'summon sulfur_cube 28.5 80 4.5 {PersistenceRequired:1b,Size:1,'
        'equipment:{body:{id:"minecraft:tnt",count:1}},Tags:["su_inert"]}',
    )
    console.step(10)
    inert_fuse = read_entity_int("su_inert", "fuse")
    inert_unprimed = inert_fuse == -1
    console.command(
        "gamerule minecraft:tnt_explodes true",
        "kill @e[tag=su_inert]",
        "setblock 28 80 4 air",
    )

    # Part 5: death splits into exactly two baby size-1 cubes with 4 health.
    clear_sulfur()
    console.command(
        'summon sulfur_cube 34.5 80 12.5 {NoAI:1b,PersistenceRequired:1b,Size:1,Tags:["su_split"]}'
    )
    console.step(1)
    console.command("damage @e[tag=su_split,limit=1] 100 minecraft:generic")
    console.step(10)
    count_out = console.command(
        "data modify storage zcraft:a5 sulfur set value {n:0}",
        "execute store result storage zcraft:a5 sulfur.n int 1 run execute if entity @e[type=sulfur_cube]",
        "data get storage zcraft:a5 sulfur",
    )
    m = re.search(r"\bn: (-?\d+)", count_out)
    child_count = int(m.group(1)) if m else 0
    child_size = read_int_any("Size")
    child_age = read_int_any("Age")
    child_hp = read_health_any()
    split_ok = (
        child_count == 2
        and child_size == 0
        and child_age is not None
        and child_age < 0
        and child_hp == 4.0
    )
    clear_sulfur()

    # Part 6: buoyant regular body item floats in water without damage.
    console.command("fill 40 80 20 44 83 24 water")
    console.command(
        'summon sulfur_cube 42.5 80 22.5 {PersistenceRequired:1b,Size:1,'
        'equipment:{body:{id:"minecraft:dirt",count:1}},Tags:["su_buoy"]}',
    )
    max_y = 80.0
    for _ in range(6):
        console.step(10)
        _, y, _ = probe_position(console, "su_buoy")
        max_y = max(max_y, y)
    buoyant = max_y > 80.15
    buoyant_hp = read_health("su_buoy") == 8.0
    clear_sulfur()
    console.command("fill 40 80 20 44 83 24 air")

    return [{
        "size_health": size_health,
        "nbt_sizes": nbt_sizes,
        "ate_item": ate_item,
        "primed": primed,
        "exploded_ok": exploded_ok,
        "inert_unprimed": inert_unprimed,
        "split_ok": split_ok,
        "buoyant": buoyant,
        "buoyant_hp": buoyant_hp,
    }]


def family_scene(console, animals):
    # Separate lanes keep all breeding pairs outside the parent search box.
    for i, kind in enumerate(animals):
        z = i * 8 - 8
        console.command(
            f'summon {kind} 10.5 80 {z + 0.5} {{NoAI:1b}}',
            f'summon {kind} 4.5 80 {z + 0.5} {{Age:-24000,Tags:["young_{kind}"]}}',
            *(f'summon {kind} {x}.5 80 {z + 0.5} {{InLove:600}}' for x in (25, 27)))
    frames = []
    previous = 0
    for tick in [0, 20, 40, 57, 60, 80]:
        if tick:
            console.step(tick - previous)
        previous = tick
        out = console.command(
            "data modify storage zcraft:a4 family set value {}",
            *(f"execute store result storage zcraft:a4 family.{kind} int 1 if entity @e[type={kind}]"
              for kind in animals),
            "data get storage zcraft:a4 family")
        counts = {kind: int(value) for kind, value in re.findall(r"\b(\w+): (\d+)(?=[,}])", out)}
        if counts.keys() != set(animals):
            raise RuntimeError(out)
        near = []
        if tick in (0, 40):
            for i, kind in enumerate(animals):
                x, _, z = probe_position(console, f"young_{kind}")
                near.append((x - 10.5)**2 + (z - (i * 8 - 7.5))**2 <= 16)
        frames.append({"tick": tick, "near": near, "counts": [counts[k] for k in animals]})
    return frames


if __name__ == "__main__":
    with TemporaryDirectory(prefix="zcraft-a4-") as temp:
        work = Path(temp)
        water = "      water: 0\n" if {"--schools", "--marine", "--guardians", "--frogs", "--hunters"}.intersection(sys.argv[2:]) else ""
        (work / "spigot.yml").write_text(
            "world-settings:\n  default:\n    entity-activation-range:\n      animals: 0\n      monsters: 0\n" + water)
        if "--fire" in sys.argv[2:]:
            from paper_light_parity import build_probe
            build_probe(Path(sys.argv[1]), work, "PaperFireProbe", (), "commands:\n  zfire: {}\n")
        if "--schools" in sys.argv[2:]:
            from paper_light_parity import build_probe
            build_probe(Path(sys.argv[1]), work, "PaperSchoolProbe", (), "commands:\n  zschool: {}\n")
        with paper_server(Path(sys.argv[1]), work, "server-port=0\n") as server:
            print(json.dumps(scene(
                server,
                "--families" in sys.argv[2:],
                "--endermites" in sys.argv[2:],
                "--spiders" in sys.argv[2:],
                "--skeletons" in sys.argv[2:],
                "--silverfish" in sys.argv[2:],
                "--zombies" in sys.argv[2:],
                "--drowned" in sys.argv[2:],
                "--enderman" in sys.argv[2:],
                "--cubes" in sys.argv[2:],
                "--sulfur" in sys.argv[2:],
                "--phantom" in sys.argv[2:],
                "--witch" in sys.argv[2:],
                "--bat" in sys.argv[2:],
                "--ocelot" in sys.argv[2:],
                "--cat" in sys.argv[2:],
                "--wolf" in sys.argv[2:],
                "--parrot" in sys.argv[2:],
                "--panda" in sys.argv[2:],
                "--strider" in sys.argv[2:],
                "--fox" in sys.argv[2:],
                "--equines" in sys.argv[2:],
                "--bees" in sys.argv[2:],
                "--puffers" in sys.argv[2:],
                "--schools" in sys.argv[2:],
                "--marine" in sys.argv[2:],
                "--guardians" in sys.argv[2:],
                "--turtles" in sys.argv[2:],
                "--frogs" in sys.argv[2:],
                "--hunters" in sys.argv[2:],
                "--fire" in sys.argv[2:],
                "--armadillo" in sys.argv[2:],
                "--goat" in sys.argv[2:],
                "--helpers" in sys.argv[2:],
                "--camels" in sys.argv[2:],
                "--happy-ghast" in sys.argv[2:],
                "--piglins" in sys.argv[2:],
                "--hoglins" in sys.argv[2:],
            ), indent=2))
