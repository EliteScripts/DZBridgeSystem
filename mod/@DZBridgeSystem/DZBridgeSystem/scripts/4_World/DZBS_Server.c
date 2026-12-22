// DZBridgeSystem server logic. Called by the action (4_World) and by MissionServer (5_Mission).
//
// Safety rules:
// - the player only leaves if the relay's lock is in place (otherwise they could come back to the source);
// - the "saved" ack is only written for a player who left through us, alive, AFTER the disconnect
//   save: the relay never captures a stale row;
// - a trip cancelled before departure (movement, combat) sends "cancel": lock released;
// - a locked player without an arrival order is refused before any character creation;
// - on arrival: position, save, "arrived" ack, THEN removal of the arrival order.

class DZBS_Pending
{
	PlayerBase player;
	ref DZBS_GateConf gate;
	int started;
	vector startPos;
	bool noticed;
	bool lay; // seen lying down: getting up now cancels
}

// Immediate disconnect of a departing player: hooked by MissionServer (5_Mission).
// Temporary character of a player not loaded from the database, awaiting a decision.
class DZBS_Ghost
{
	PlayerBase player;
	int deadline;
}

class DZBS_Kicker
{
	void Kick(PlayerBase player, PlayerIdentity identity) {}
}

// Repeated Save() after the arrival ack, until closure by the relay (which only closes
// after a save later than the first ack it saw).
class DZBS_Resave
{
	PlayerBase player;
	int due;
}

// Sleeping spot: top of the bed (world) and heading of the lying body.
class DZBS_BedSpot
{
	string gate;
	vector pos;
	float yaw;
}

class DZBS_Server
{
	static ref DZBS_Kicker s_Kicker;
	protected static ref DZBS_ServerConf s_Conf;
	protected static ref map<string, ref DZBS_Pending> s_Pending = new map<string, ref DZBS_Pending>();
	protected static ref map<string, string> s_SentTid = new map<string, string>();
	protected static ref map<string, bool> s_Refused = new map<string, bool>();
	protected static ref map<string, ref DZBS_Ghost> s_Ghosts = new map<string, ref DZBS_Ghost>();
	// Cancellations waiting for the lock (uid → time): written with its tid as soon as it appears.
	protected static ref map<string, int> s_CancelWait = new map<string, int>();
	protected static ref map<string, ref DZBS_Resave> s_Resave = new map<string, ref DZBS_Resave>();
	protected static ref array<Man> s_Players = new array<Man>();
	protected static ref map<string, Object> s_Smoke = new map<string, Object>(); // gate id → smoke carrier (default bed)
	protected static ref map<string, vector> s_SmokeAt = new map<string, vector>(); // gate id → smoke world position (decor)
	protected static ref map<string, bool> s_SmokeOn = new map<string, bool>();     // gate id → last state sent to clients
	protected static ref array<ref DZBS_BedSpot> s_Spots = new array<ref DZBS_BedSpot>(); // beds: departure and wake-up
	protected static ref map<string, int> s_OccLast = new map<string, int>();  // last count written
	protected static ref map<string, int> s_OccAt = new map<string, int>();    // GetTime() of the last write
	protected static int s_OccNext;
	protected static ref map<string, bool> s_Wake = new map<string, bool>(); // arrived on a bed, to wake up

	protected static const int OBJECT_FLAGS = ECE_SETUP | ECE_UPDATEPATHGRAPH | ECE_CREATEPHYSICS | ECE_NOLIFETIME | ECE_DYNAMIC_PERSISTENCY;
	protected static const int KICK_DELAY_MS = 600;     // lets the travel RPC reach the client
	protected static const int REFUSE_FALLBACK_MS = 5000;  // without config: max wait for the relay's reply
	protected static const int CANCEL_WAIT_MS = 120000;    // beyond this, the relay's capture deadline cancels
	protected static const int OCC_TICK_MS = 5000;         // occupancy counting and reading
	protected static const int OCC_KEEPALIVE_MS = 30000;   // count rewritten even if unchanged
	protected static const int OCC_MAX_AGE_S = 60;         // older data: unknown, no smoke
	protected static const int RESAVE_MS = 5000;           // Save() repeated after arrival, until closure
	// Sleep: minimum time lying down (animation + eyes closing client-side), movement tolerance
	// once lying down, maximum speed to lie down, wake-up delay after READY.
	protected static const int SLEEP_MIN_MS = 4000;
	protected static const float SLEEP_MOVE_M = 1.5;
	protected static const float STILL_SPEED = 0.5;        // m/s
	// Bed: orientation of the lying player relative to the bed's long axis (to tune in game, in degrees).
	protected static const float BED_YAW_OFFSET = 0;
	protected static const float BED_BUSY_M = 1.0;         // a player within 1 m of the bed occupies it
	// Gate decor: ObjectSpawner export from the editor, one file per map ($profile:dzbs/dzbs_<map_id>.json);
	// the server places the objects within SCENE_RADIUS_M of the bed of one of its gates.
	protected static const float SCENE_RADIUS_M = 40;

	// ── Configuration ──

	static void Init()
	{
		s_Conf = null;
		DZBS_ServerConf c;
		string err;
		if (!JsonFileLoader<DZBS_ServerConf>.LoadFile(DZBS_Paths.CONF, c, err))
		{
			Print("[DZBS] ERROR config: " + err + " — travel disabled (run dzbs-node generate)");
			return;
		}
		if (!Valid(c))
			return;
		MakeDirectory(DZBS_Paths.ROOT);
		MakeDirectory(DZBS_Paths.OUTBOX);
		s_Conf = c;
		Print("[DZBS] config loaded: map " + c.map_id + ", " + c.gates.Count() + " gate(s)");
	}

	protected static bool Valid(DZBS_ServerConf c)
	{
		if (!c || !c.gates || c.combat_window_ms < 0 || c.cooldown_ms < 0 || c.lock_notice_ms <= 0 || c.action_radius <= 0 || c.retry_ms <= 0 || c.retry_max <= 0)
		{
			Print("[DZBS] ERROR config: settings missing or invalid — travel disabled");
			return false;
		}
		foreach (DZBS_GateConf g : c.gates)
		{
			bool ok = g && g.id != "" && g.pos && g.pos.Count() == 3 && g.ip != "" && g.port > 0 && g.travel_ms >= 0 && g.departure_ms >= 0;
			ok = ok && (g.protection == "none" || g.protection == "safezone" || (g.protection == "walls" && g.walls != ""));
			if (!ok)
			{
				Print("[DZBS] ERROR config: invalid gate — travel disabled");
				return false;
			}
		}
		return true;
	}

	// Gate without decor: a bed (mod class, vanilla camp-bed model).
	protected static const string BED_CLASS = "DZBS_Bed";
	protected static const string WRECK_CLASS = "DZBS_Wreck";
	// Fallback if server.json comes from a node that does not write them: same values as
	// WRECK_OFFSET of dzbs-node (gamecfg.rs).
	protected static const vector WRECK_DEFAULT = "-4.5 0 0";
	protected static const float WRECK_YAW_DEFAULT = 0;

	// ── Gate objects and walls (not saved in the world: recreated at every start) ──

	static void SpawnObjects()
	{
		if (!s_Conf)
			return;
		ObjectSpawnerJson scene = LoadScene();
		foreach (DZBS_GateConf g : s_Conf.gates)
		{
			int beds = 0;
			if (scene)
				beds = SpawnScene(g, scene);
			// Gate without a bed in the decor: camp bed and default decor.
			if (beds == 0)
				SpawnDefaultBed(g);
			// Decor without a barrel: smoke at the gate, shifted by smoke_offset.
			else if (!s_SmokeAt.Contains(g.id))
				s_SmokeAt.Set(g.id, g.Pos() + SmokeOffset(g));
			if (g.protection == "walls")
				SpawnWalls(g);
		}
		if (scene)
			SpawnLooseDecor(scene);
		if (s_Conf.missile_enabled && s_Conf.missile_sites)
		{
			DZBS_Missile.Configure(s_Conf.missile_countdown_ms / 1000.0, s_Conf.missile_reload_ms / 1000.0);
			foreach (DZBS_MissileSiteConf ms : s_Conf.missile_sites)
			{
				if (ms && ms.pos && ms.pos.Count() == 3)
					DZBS_Missile.SpawnBase(ms.name, Vector(ms.pos[0], ms.pos[1], ms.pos[2]), ms.heading);
			}
		}
		GetGame().GetWorld().ProcessMarkedObjectsForPathgraphUpdate();
		Print("[DZBS] " + s_Spots.Count() + " lit(s) pour " + s_Conf.gates.Count() + " porte(s)");
	}

	protected static ObjectSpawnerJson LoadScene()
	{
		string file = "dzbs_" + s_Conf.map_id + ".json";
		string path = DZBS_Paths.ROOT + "/" + file;
		if (!FileExist(path))
			return null;
		ObjectSpawnerJson scene;
		string err;
		if (!JsonFileLoader<ObjectSpawnerJson>.LoadFile(path, scene, err) || !scene || !scene.Objects)
		{
			Print("[DZBS] ERROR decor " + file + " unreadable: " + err);
			return null;
		}
		return scene;
	}

	static vector SmokeOffset(DZBS_GateConf g)
	{
		if (g.smoke_offset && g.smoke_offset.Count() == 3)
			return Vector(g.smoke_offset[0], g.smoke_offset[1] + 1.0, g.smoke_offset[2]);
		return "2 1 0";
	}

	// Decor objects far from every gate: placed as well (everything in the file is shown);
	// a bed there is decor only (no departure). Barrels are never placed.
	protected static void SpawnLooseDecor(ObjectSpawnerJson scene)
	{
		int n = 0;
		foreach (ITEM_SpawnerObject item : scene.Objects)
		{
			if (!item || item.name == "")
				continue;
			vector p = Vector(item.pos[0], item.pos[1], item.pos[2]);
			bool close = false;
			foreach (DZBS_GateConf g : s_Conf.gates)
			{
				if (Dist2D(p, g.Pos()) <= SCENE_RADIUS_M)
					close = true;
			}
			string low = item.name;
			low.ToLower();
			if (close || low.IndexOf("bldr_misc_firebarrel") == 0)
				continue;
			if (SpawnSceneObject(item, low, p))
				n++;
			else
				Print("[DZBS] ERROR decor " + item.name + " not created (no gate nearby)");
		}
		if (n > 0)
			Print("[DZBS] " + n + " decor object(s) away from the gates");
	}

	// Decor objects near the gate's bed; each bed ("beds" model) becomes a departure
	// and wake-up spot. Returns the number of beds.
	protected static int SpawnScene(DZBS_GateConf g, ObjectSpawnerJson scene)
	{
		int beds = 0;
		int decor = 0;
		float gap = 0;
		foreach (ITEM_SpawnerObject item : scene.Objects)
		{
			if (!item || item.name == "")
				continue;
			vector p = Vector(item.pos[0], item.pos[1], item.pos[2]);
			if (Dist2D(p, g.Pos()) > SCENE_RADIUS_M)
				continue;
			string low = item.name;
			low.ToLower();
			// Fire barrels of the editor (BuilderItems, Sakhal DLC model): not placed; the first one
			// marks where the gate's red occupancy smoke rises (next to the building).
			if (low.IndexOf("bldr_misc_firebarrel") == 0)
			{
				if (!s_SmokeAt.Contains(g.id))
					s_SmokeAt.Set(g.id, Ground(p[0], p[1] + 1.0, p[2], null));
				continue;
			}
			Object o = SpawnSceneObject(item, low, p);
			if (!o)
			{
				Print("[DZBS] ERROR decor " + item.name + " not created (gate " + g.id + ")");
				continue;
			}
			decor++;
			if (low.Contains("\\beds\\") || low.Contains("/beds/"))
			{
				DZBS_BedSpot spot = AddSpot(g.id, o);
				gap = Math.Max(gap, Math.AbsFloat(spot.pos[1] - GetGame().SurfaceY(spot.pos[0], spot.pos[2])));
				beds++;
			}
		}
		if (decor > 0)
			Print("[DZBS] gate " + g.id + ": " + decor + " decor object(s) including " + beds + " bed(s), max bed/terrain gap " + gap.ToString() + " m");
		return beds;
	}

	// .p3d path: static object, orientation in radians (editor export, like the vanilla
	// spawner). Class: orientation in degrees.
	protected static Object SpawnSceneObject(ITEM_SpawnerObject item, string low, vector p)
	{
		vector ypr = Vector(item.ypr[0], item.ypr[1], item.ypr[2]);
		float scale = item.scale;
		if (scale <= 0)
			scale = 1;
		if (low.Contains("\\") || low.Contains("/"))
			return GetGame().CreateStaticObjectUsingP3D(item.name, p, ypr, scale, false, true);
		string cls = item.name;
		Object o = GetGame().CreateObjectEx(cls, p, OBJECT_FLAGS, RF_IGNORE);
		if (o)
		{
			o.SetOrientation(ypr);
			if (scale != 1)
				o.SetScale(scale);
		}
		return o;
	}

	// Sleeping spot: middle of the bed's top (collision box, then vertical shot onto the
	// canvas), body along the bed's long axis.
	protected static DZBS_BedSpot AddSpot(string gate_id, Object bed)
	{
		DZBS_BedSpot spot = new DZBS_BedSpot();
		spot.gate = gate_id;
		spot.yaw = bed.GetOrientation()[0] + BED_YAW_OFFSET;
		vector top = bed.GetPosition();
		vector mm[2];
		if (bed.GetCollisionBox(mm))
		{
			top = bed.ModelToWorld(Vector((mm[0][0] + mm[1][0]) * 0.5, mm[1][1], (mm[0][2] + mm[1][2]) * 0.5));
			if (mm[1][0] - mm[0][0] > mm[1][2] - mm[0][2])
				spot.yaw = spot.yaw + 90; // bed lengthwise on the model's x axis
		}
		spot.pos = top;
		vector hit;
		vector dir;
		int comp;
		if (DayZPhysics.RaycastRV(top + Vector(0, 0.5, 0), top - Vector(0, 1.0, 0), hit, dir, comp, null, null, null, false, false, ObjIntersectGeom))
			spot.pos = hit;
		s_Spots.Insert(spot);
		return spot;
	}

	// Camp bed at the gate's bed point (server.json), with its default decor.
	protected static void SpawnDefaultBed(DZBS_GateConf g)
	{
		vector p = g.Pos();
		if (p[1] <= 0)
			p[1] = GetGame().SurfaceY(p[0], p[2]);
		Object o = GetGame().CreateObjectEx(BED_CLASS, p, OBJECT_FLAGS, RF_IGNORE);
		if (!o)
		{
			Print("[DZBS] ERROR object not created for gate " + g.id);
			return;
		}
		o.SetOrientation(Vector(g.yaw, 0, 0));
		DZBS_Bed bed = DZBS_Bed.Cast(o);
		if (bed)
		{
			if (g.smoke_offset && g.smoke_offset.Count() == 3)
				bed.DZBS_SetSmokeOffset(g.smoke_offset[0], g.smoke_offset[1], g.smoke_offset[2]);
			s_Smoke.Set(g.id, bed);
		}
		DZBS_BedSpot spot = new DZBS_BedSpot();
		spot.gate = g.id;
		vector b = o.GetPosition();
		spot.pos = Ground(b[0], b[1] + 1.0, b[2], null);
		spot.yaw = o.GetOrientation()[0] + BED_YAW_OFFSET;
		s_Spots.Insert(spot);
		SpawnDecor(g, o);
	}

	// Decor around the bed: truck wreck, placed on the ground in the bed's frame (no fire barrel).
	protected static void SpawnDecor(DZBS_GateConf g, Object bed)
	{
		vector wreck = WRECK_DEFAULT;
		float wreckYaw = WRECK_YAW_DEFAULT;
		if (g.wreck_offset && g.wreck_offset.Count() == 4)
		{
			wreck = Vector(g.wreck_offset[0], g.wreck_offset[1], g.wreck_offset[2]);
			wreckYaw = g.wreck_offset[3];
		}
		SpawnOnGround(WRECK_CLASS, bed, wreck, wreckYaw, g.id);
	}

	protected static void SpawnOnGround(string cls, Object bed, vector offset, float yaw, string gate_id)
	{
		vector p = bed.ModelToWorld(Vector(offset[0], 0, offset[2]));
		p[1] = GetGame().SurfaceY(p[0], p[2]) + offset[1];
		Object o = GetGame().CreateObjectEx(cls, p, OBJECT_FLAGS, RF_IGNORE);
		if (!o)
		{
			Print("[DZBS] ERROR " + cls + " not created for gate " + gate_id);
			return;
		}
		o.SetOrientation(Vector(bed.GetOrientation()[0] + yaw, 0, 0));
	}

	// Walls: file in the game's ObjectSpawner format (editor export), placed by the vanilla code.
	protected static void SpawnWalls(DZBS_GateConf g)
	{
		string path = DZBS_Paths.ROOT + "/" + g.walls;
		ObjectSpawnerJson spawner;
		string err;
		if (!JsonFileLoader<ObjectSpawnerJson>.LoadFile(path, spawner, err) || !spawner || !spawner.Objects)
		{
			Print("[DZBS] ERREUR murs de la porte " + g.id + " : " + err);
			return;
		}
		foreach (ITEM_SpawnerObject item : spawner.Objects)
			ObjectSpawnerHandler.SpawnObject(item);
		Print("[DZBS] gate " + g.id + ": " + spawner.Objects.Count() + " wall element(s)");
	}

	// Gates sent to the client to offer the action (ground positions, 2D).
	static void SendGates(PlayerBase player, PlayerIdentity identity)
	{
		if (!s_Conf || !player || !identity)
			return;
		array<vector> pos = new array<vector>;
		TStringArray text = new TStringArray;
		foreach (DZBS_BedSpot spot : s_Spots)
		{
			DZBS_GateConf g = GateById(spot.gate);
			if (!g)
				continue;
			pos.Insert(Vector(spot.pos[0], 0, spot.pos[2]));
			text.Insert("#STR_DZBS_SLEEP_WAKE|" + g.dest_name);
		}
		Param3<ref array<vector>, ref TStringArray, float> data = new Param3<ref array<vector>, ref TStringArray, float>(pos, text, s_Conf.action_radius);
		GetGame().RPCSingleParam(player, DZBS_RPC.GATES, data, true, identity);
		// Smokes already lit (the newcomer missed the change).
		foreach (string sg, bool lit : s_SmokeOn)
		{
			vector sp;
			if (lit && s_SmokeAt.Find(sg, sp))
				GetGame().RPCSingleParam(player, DZBS_RPC.SMOKE, new Param3<string, vector, bool>(sg, sp, true), true, identity);
		}
		// Arrived on a bed: lying down under the black screen; the eyes open, and the player gets up on their own.
		if (s_Wake.Contains(identity.GetId()))
		{
			s_Wake.Remove(identity.GetId());
			GetGame().RPCSingleParam(player, DZBS_RPC.EMOTE, new Param1<int>(EmoteConstants.ID_EMOTE_LYINGDOWN), true, identity);
		}
		// Character in place (arrival already applied in OnClientReadyEvent): the client can
		// remove its arrival screen.
		GetGame().RPCSingleParam(player, DZBS_RPC.READY, new Param1<bool>(true), true, identity);
	}

	protected static float Dist2D(vector a, vector b)
	{
		a[1] = 0;
		b[1] = 0;
		return vector.Distance(a, b);
	}

	protected static DZBS_GateConf GateById(string id)
	{
		foreach (DZBS_GateConf g : s_Conf.gates)
		{
			if (g.id == id)
				return g;
		}
		return null;
	}

	// Another living player is on this bed (lying or standing on it).
	protected static bool BedBusy(DZBS_BedSpot spot, Man self)
	{
		array<Man> players = new array<Man>;
		GetGame().GetPlayers(players);
		foreach (Man m : players)
		{
			if (m && m != self && m.IsAlive() && vector.DistanceSq(m.GetPosition(), spot.pos) < BED_BUSY_M * BED_BUSY_M)
				return true;
		}
		return false;
	}

	// Nearest free bed within action range. `busy`: a bed in range, but occupied.
	protected static DZBS_BedSpot BedNear(vector p, Man self, out bool busy)
	{
		busy = false;
		DZBS_BedSpot best;
		float bestD = s_Conf.action_radius;
		foreach (DZBS_BedSpot spot : s_Spots)
		{
			float d = Dist2D(p, spot.pos);
			if (d > bestD)
				continue;
			if (BedBusy(spot, self))
			{
				busy = true;
				continue;
			}
			best = spot;
			bestD = d;
		}
		return best;
	}

	// Free bed of the arrival gate, at random (null: all occupied or none).
	protected static DZBS_BedSpot FreeBed(string gate_id, Man self)
	{
		array<DZBS_BedSpot> free = new array<DZBS_BedSpot>;
		foreach (DZBS_BedSpot spot : s_Spots)
		{
			if (spot.gate == gate_id && !BedBusy(spot, self))
				free.Insert(spot);
		}
		if (free.Count() == 0)
			return null;
		return free.GetRandomElement();
	}

	protected static DZBS_LockFile ReadLock(string uid)
	{
		DZBS_LockFile l;
		string err;
		if (!JsonFileLoader<DZBS_LockFile>.LoadFile(DZBS_Paths.Lock(uid), l, err) || !l || l.tid == "")
			return null;
		return l;
	}

	// Empty `tid`: message without a transfer (hello, cancellation before the lock).
	// Cancellation always tied to the lock's tid: a late message cannot target another transfer.
	// Lock not yet placed: the cancellation waits for it to appear (TickCancelWait).
	protected static void WriteCancel(string uid)
	{
		DZBS_LockFile l = ReadLock(uid);
		if (!l)
		{
			s_CancelWait.Set(uid, GetGame().GetTime());
			return;
		}
		s_CancelWait.Remove(uid);
		WriteMsg("cancel", uid, l.tid);
	}

	protected static void TickCancelWait()
	{
		if (s_CancelWait.Count() == 0)
			return;
		array<string> uids = s_CancelWait.GetKeyArray();
		foreach (string uid : uids)
		{
			if (s_Pending.Contains(uid))
			{
				s_CancelWait.Remove(uid); // new request: it takes the transfer over
				continue;
			}
			DZBS_LockFile l = ReadLock(uid);
			if (l)
			{
				s_CancelWait.Remove(uid);
				WriteMsg("cancel", uid, l.tid);
			}
			else if (GetGame().GetTime() - s_CancelWait.Get(uid) > CANCEL_WAIT_MS)
			{
				s_CancelWait.Remove(uid);
			}
		}
	}

	protected static void TickResave()
	{
		if (s_Resave.Count() == 0)
			return;
		int now = GetGame().GetTime();
		array<string> uids = s_Resave.GetKeyArray();
		foreach (string uid : uids)
		{
			DZBS_Resave r = s_Resave.Get(uid);
			if (!r || !r.player || !r.player.GetIdentity())
			{
				s_Resave.Remove(uid); // disconnected: the disconnect save is enough
				continue;
			}
			if (!FileExist(DZBS_Paths.Arrival(uid)))
			{
				s_Resave.Remove(uid); // the relay has closed
				continue;
			}
			if (now < r.due)
				continue;
			// Repeated until the relay has closed: a restarted relay (reference lost)
			// or a late one always sees a save later than its reference.
			r.player.Save();
			r.due = now + RESAVE_MS;
		}
	}

	protected static bool WriteMsg(string kind, string uid, string tid = "")
	{
		string path = DZBS_Paths.OUTBOX + "/" + kind + "_" + uid + "_" + GetGame().GetTime().ToString() + ".json";
		string err;
		bool ok;
		if (tid == "")
		{
			DZBS_UidMsg u = new DZBS_UidMsg();
			u.uid = uid;
			ok = JsonFileLoader<DZBS_UidMsg>.SaveFile(path, u, err);
		}
		else
		{
			DZBS_TidMsg t = new DZBS_TidMsg();
			t.uid = uid;
			t.tid = tid;
			ok = JsonFileLoader<DZBS_TidMsg>.SaveFile(path, t, err);
		}
		if (ok)
			return true;
		Print("[DZBS] message " + kind + " not written: " + err);
		return false;
	}

	// ── Departure ──

	static void RequestTravel(PlayerBase player)
	{
		PlayerIdentity id = player.GetIdentity();
		if (!id || IsRefused(id.GetId()))
			return; // temporary character: never a trip
		if (!s_Conf)
		{
			Notify(player, DZBS_Status.FORBIDDEN);
			return;
		}
		string uid = id.GetId();
		if (!DZBS_Paths.SafeUid(uid))
		{
			Print("[DZBS] unexpected player identifier, travel refused");
			return;
		}
		bool busy;
		DZBS_BedSpot spot = BedNear(player.GetPosition(), player, busy);
		if (!spot)
		{
			if (busy)
				Notify(player, DZBS_Status.FORBIDDEN); // bed in range, but occupied
			else
				Notify(player, DZBS_Status.FAR);
			return;
		}
		DZBS_GateConf gate = GateById(spot.gate);
		if (!gate)
		{
			Notify(player, DZBS_Status.FORBIDDEN);
			return;
		}
		// No sleeping in combat, in a contaminated zone, or while moving.
		if (player.DZBS_InCombat(s_Conf.combat_window_ms))
		{
			Notify(player, DZBS_Status.COMBAT);
			return;
		}
		if (player.DZBS_InDanger())
		{
			Notify(player, DZBS_Status.FORBIDDEN);
			return;
		}
		if (GetVelocity(player).Length() > STILL_SPEED)
		{
			Notify(player, DZBS_Status.MOVED);
			return;
		}
		if (s_Pending.Contains(uid) || FileExist(DZBS_Paths.Lock(uid)))
		{
			Notify(player, DZBS_Status.WAIT);
			return;
		}
		if (player.DZBS_OnCooldown(s_Conf.cooldown_ms))
		{
			Notify(player, DZBS_Status.WAIT);
			return;
		}
		DZBS_ReqMsg msg = new DZBS_ReqMsg();
		msg.uid = uid;
		msg.gate = gate.id;
		// Stale refusal from a previous trip: must not cancel this new request.
		DeleteFile(DZBS_Paths.Refused(uid));
		string err;
		string path = DZBS_Paths.OUTBOX + "/req_" + uid + "_" + GetGame().GetTime().ToString() + ".json";
		if (!JsonFileLoader<DZBS_ReqMsg>.SaveFile(path, msg, err))
		{
			Print("[DZBS] request not written: " + err);
			Notify(player, DZBS_Status.FORBIDDEN);
			return;
		}
		// Lying on the bed: sleep hides the wait for the relay.
		LieOnBed(player, spot);
		DZBS_Pending p = new DZBS_Pending();
		p.player = player;
		p.gate = gate;
		p.started = GetGame().GetTime();
		p.startPos = player.GetPosition();
		s_Pending.Set(uid, p);
		s_CancelWait.Remove(uid);
		player.DZBS_MarkRequest();
		GetGame().RPCSingleParam(player, DZBS_RPC.EMOTE, new Param1<int>(EmoteConstants.ID_EMOTE_LYINGDOWN), true, id);
		// The client closes the eyes (fade to black) at the end of this delay.
		GetGame().RPCSingleParam(player, DZBS_RPC.COUNTDOWN, new Param2<string, int>(gate.dest_world, SleepMs(gate)), true, id);
	}

	protected static int SleepMs(DZBS_GateConf gate)
	{
		return Math.Max(gate.departure_ms, SLEEP_MIN_MS);
	}

	// The lying emote rolls the body to the side: start this far to the right of the
	// bed's middle so the body ends up on the bed (measured on a camp bed).
	protected static const float LIE_SIDE_OFFSET = 0.35;

	// Same rule as DZBS_LieDown on the client: an item in hands with no room in the
	// inventory means prone (body centred on the player), not the sleeping emote.
	protected static float LieSideOffset(PlayerBase player)
	{
		EntityAI held = player.GetItemInHands();
		if (!held)
			return LIE_SIDE_OFFSET;
		InventoryLocation il = new InventoryLocation();
		if (player.GetInventory().FindFreeLocationFor(held, FindInventoryLocationType.ATTACHMENT | FindInventoryLocationType.CARGO, il))
			return LIE_SIDE_OFFSET;
		return 0;
	}

	protected static void LieOnBed(PlayerBase player, DZBS_BedSpot spot)
	{
		vector fwd = Vector(spot.yaw, 0, 0).AnglesToVector();
		vector right = Vector(fwd[2], 0, -fwd[0]);
		player.SetPosition(spot.pos + right * LieSideOffset(player));
		player.SetOrientation(Vector(spot.yaw, 0, 0));
	}

	// Travel status: icon on the client, right of the stamina bar (no chat message).
	protected static void Notify(PlayerBase player, int code)
	{
		if (player && player.GetIdentity())
			GetGame().RPCSingleParam(player, DZBS_RPC.STATUS, new Param1<int>(code), true, player.GetIdentity());
	}

	protected static void Cancel(string uid, DZBS_Pending p, int code)
	{
		s_Pending.Remove(uid);
		WriteCancel(uid);
		if (p.player && p.player.GetIdentity())
		{
			GetGame().RPCSingleParam(p.player, DZBS_RPC.CANCEL, new Param1<int>(0), true, p.player.GetIdentity());
			Notify(p.player, code);
		}
	}

	// Called every 0.5 s by MissionServer.
	static void Tick()
	{
		TickGhosts(); // even without config: a refused player must be cut
		TickCancelWait();
		TickResave();
		if (!s_Conf)
			return;
		TickPending();
		TickZones();
		TickOccupancy();
	}

	protected static void TickPending()
	{
		if (s_Pending.Count() == 0)
			return;
		array<string> uids = s_Pending.GetKeyArray();
		foreach (string uid : uids)
		{
			DZBS_Pending p = s_Pending.Get(uid);
			if (!p || !p.player || !p.player.GetIdentity() || !p.player.IsAlive())
			{
				// Player gone or dead before departure: nothing was saved for the trip.
				s_Pending.Remove(uid);
				WriteCancel(uid);
				continue;
			}
			if (FileExist(DZBS_Paths.Refused(uid)))
			{
				// Compliance refused by the relay (no lock placed): departure cancelled, "forbidden" icon.
				DeleteFile(DZBS_Paths.Refused(uid));
				Cancel(uid, p, DZBS_Status.FORBIDDEN);
				continue;
			}
			if (p.player.DZBS_HitSince(p.started))
			{
				Cancel(uid, p, DZBS_Status.COMBAT);
				continue;
			}
			// Getting up and moving away from the bed before falling asleep cancels.
			if (Dist2D(p.player.GetPosition(), p.startPos) > SLEEP_MOVE_M)
			{
				Cancel(uid, p, DZBS_Status.MOVED);
				continue;
			}
			// Getting up on the spot cancels too: no departure while the character is rising,
			// cancelled as soon as they are up.
			int lying = LieState(p.player);
			if (lying == LIE_DOWN)
				p.lay = true;
			else if (p.lay && lying == LIE_NONE)
			{
				Cancel(uid, p, DZBS_Status.MOVED);
				continue;
			}
			int elapsed = GetGame().GetTime() - p.started;
			DZBS_LockFile l = ReadLock(uid);
			if (!l)
			{
				if (!p.noticed && elapsed > s_Conf.lock_notice_ms)
				{
					p.noticed = true;
					Notify(p.player, DZBS_Status.WAIT);
				}
				continue;
			}
			if (elapsed < SleepMs(p.gate) || (p.lay && lying == LIE_RISING))
				continue;
			s_Pending.Remove(uid);
			Depart(uid, p, l);
		}
	}

	protected static const int LIE_NONE = 0;
	protected static const int LIE_DOWN = 1;
	protected static const int LIE_RISING = 2;

	// Seen by the server: sleeping emote, or prone when an item had to stay in hands (DZBS_LieDown).
	protected static int LieState(PlayerBase player)
	{
		EmoteManager em = player.GetEmoteManager();
		if (em && em.m_bEmoteIsPlaying)
		{
			if (em.m_Callback)
			{
				int state = em.m_Callback.GetState();
				if (state == HumanCommandActionCallback.STATE_LOOP_END || state == HumanCommandActionCallback.STATE_LOOP_END2)
					return LIE_RISING;
			}
			return LIE_DOWN;
		}
		if (player.IsPlayerInStance(DayZPlayerConstants.STANCEMASK_PRONE | DayZPlayerConstants.STANCEMASK_RAISEDPRONE))
			return LIE_DOWN;
		return LIE_NONE;
	}

	protected static void Depart(string uid, DZBS_Pending p, DZBS_LockFile l)
	{
		PlayerIdentity id = p.player.GetIdentity();
		s_SentTid.Set(uid, l.tid);
		string title = "Waking up at " + p.gate.dest_name + "…";
		Param7<string, int, string, string, int, int, int> data = new Param7<string, int, string, string, int, int, int>(p.gate.ip, p.gate.port, title, p.gate.dest_world, p.gate.travel_ms, s_Conf.retry_ms, s_Conf.retry_max);
		GetGame().RPCSingleParam(p.player, DZBS_RPC.TRAVEL, data, true, id);
		if (s_Kicker)
			GetGame().GetCallQueue(CALL_CATEGORY_GAMEPLAY).CallLater(s_Kicker.Kick, KICK_DELAY_MS, false, p.player, id);
	}

	// ── Protected zones ──

	protected static void TickZones()
	{
		GetGame().GetPlayers(s_Players);
		foreach (Man m : s_Players)
		{
			PlayerBase pb = PlayerBase.Cast(m);
			if (!pb || !pb.IsAlive() || !pb.GetIdentity() || IsRefused(pb.GetIdentity().GetId()))
				continue; // temporary character: stays protected (GhostReady)
			bool inside = false;
			foreach (DZBS_GateConf g : s_Conf.gates)
			{
				if (g.protection != "none" && g.zone_radius > 0 && Dist2D(pb.GetPosition(), g.Pos()) <= g.zone_radius)
				{
					inside = true;
					break;
				}
			}
			// Entering mid-combat does not protect (otherwise one could flee a fight inside the zone).
			if (inside && !pb.m_DZBS_Protected && pb.DZBS_InCombat(s_Conf.combat_window_ms))
				inside = false;
			pb.DZBS_SetProtected(inside);
		}
	}

	// ── Gate occupancy and the opposite gate's smoke ──

	// Every OCC_TICK_MS: counts on our side (written for the relay), reads the opposite count (smoke).
	protected static void TickOccupancy()
	{
		int now = GetGame().GetTime();
		if (now < s_OccNext)
			return;
		s_OccNext = now + OCC_TICK_MS;
		GetGame().GetPlayers(s_Players);
		foreach (DZBS_GateConf g : s_Conf.gates)
		{
			TickOccupancyGate(g, now);
		}
	}

	protected static void TickOccupancyGate(DZBS_GateConf g, int now)
	{
		int n = CountInGate(g);
		int last;
		int at;
		bool fresh = s_OccLast.Find(g.id, last) && s_OccAt.Find(g.id, at);
		if (!fresh || n != last || now - at >= OCC_KEEPALIVE_MS)
		{
			// Write failure: retried on the next tick (nothing is remembered).
			if (WriteOcc(g.id, n))
			{
				s_OccLast.Set(g.id, n);
				s_OccAt.Set(g.id, now);
			}
		}
		bool on = g.smoke && OccupiedAbroad(g.id);
		Object host;
		if (s_Smoke.Find(g.id, host) && host)
			DZBS_Smoke.Set(host, on);
		vector smokePos;
		bool was;
		if (s_SmokeAt.Find(g.id, smokePos) && (!s_SmokeOn.Find(g.id, was) || was != on))
		{
			s_SmokeOn.Set(g.id, on);
			foreach (Man m : s_Players)
			{
				PlayerBase pb = PlayerBase.Cast(m);
				if (pb && pb.GetIdentity())
					GetGame().RPCSingleParam(pb, DZBS_RPC.SMOKE, new Param3<string, vector, bool>(g.id, smokePos, on), true, pb.GetIdentity());
			}
		}
	}

	// Living players in the gate's zone.
	protected static int CountInGate(DZBS_GateConf g)
	{
		int n = 0;
		foreach (Man m : s_Players)
		{
			PlayerBase pb = PlayerBase.Cast(m);
			if (!pb || !pb.IsAlive() || !pb.GetIdentity() || IsRefused(pb.GetIdentity().GetId()))
				continue;
			vector p = pb.GetPosition();
			if (g.zone_radius > 0 && Dist2D(p, g.Pos()) <= g.zone_radius)
			{
				n++;
			}
		}
		return n;
	}

	protected static bool WriteOcc(string gate, int count)
	{
		DZBS_OccMsg o = new DZBS_OccMsg();
		o.gate = gate;
		o.count = count;
		string err;
		if (JsonFileLoader<DZBS_OccMsg>.SaveFile(DZBS_Paths.OUTBOX + "/occ_" + gate + ".json", o, err))
			return true;
		Print("[DZBS] occupancy not written: " + err);
		return false;
	}

	// Players in the opposite gate's zone? File missing, unreadable or older than OCC_MAX_AGE_S: no.
	protected static bool OccupiedAbroad(string gate)
	{
		string path = DZBS_Paths.Occupancy(gate);
		if (!FileExist(path))
			return false;
		DZBS_OccFile f;
		string err;
		if (!JsonFileLoader<DZBS_OccFile>.LoadFile(path, f, err) || !f || f.utc <= 0)
			return false;
		int age = NowUtc() - f.utc;
		return f.count > 0 && age >= -120 && age <= OCC_MAX_AGE_S;
	}

	// ── Disconnect ──

	// True if the character can be saved as alive (same conditions as PlayerBase.Save).
	static bool Savable(PlayerBase player)
	{
		return player && player.GetPlayerState() == EPlayerStates.ALIVE && !player.IsRestrained() && !player.IsUnconscious();
	}

	// After the disconnect save (super.PlayerDisconnected already executed).
	static void Disconnected(string uid, bool savable)
	{
		string sent;
		bool wasSent = s_SentTid.Find(uid, sent);
		s_SentTid.Remove(uid);
		DZBS_Pending p;
		if (s_Pending.Find(uid, p))
		{
			// Normal disconnect during preparation: we have not left.
			s_Pending.Remove(uid);
			WriteCancel(uid);
		}
		if (!wasSent || !savable || !DZBS_Paths.SafeUid(uid))
			return;
		DZBS_LockFile l = ReadLock(uid);
		if (!l || l.tid != sent || FileExist(DZBS_Paths.Arrival(uid)))
			return;
		if (!WriteMsg("saved", uid, sent))
			Print("[DZBS] save ack not written: the relay will cancel at the deadline");
	}

	// ── Connection ──

	// Lock present without an arrival order: transfer in progress, the character must not be loaded or created.
	// Decides BEFORE the character is loaded. Any verdict other than ACCEPT
	// marks the UID refused: no character will be created or saved for it on this map.
	static int Admit(string uid, out DZBS_HomeFile home)
	{
		int v = AdmitImpl(uid, home);
		if (Accepted(v))
			s_Refused.Remove(uid);
		else
			s_Refused.Set(uid, true);
		return v;
	}

	// ACCEPT and HELLO (new player: they reside on the map joined) load the character.
	static bool Accepted(int verdict)
	{
		return verdict == DZBS_Admit.ACCEPT || verdict == DZBS_Admit.HELLO;
	}

	protected static int AdmitImpl(string uid, out DZBS_HomeFile home)
	{
		if (!DZBS_Paths.SafeUid(uid) || !s_Conf)
			return DZBS_Admit.BROKEN;
		if (FileExist(DZBS_Paths.Lock(uid)))
		{
			// Arrival accepted only if the order belongs to the lock's transfer.
			// Unreadable lock (being written) or another transfer's order: we wait.
			if (ArrivalOfLock(uid))
				return DZBS_Admit.ACCEPT;
			return DZBS_Admit.TRANSFER;
		}
		if (!FileExist(DZBS_Paths.Home(uid)))
			return NoMarkerVerdict(home);
		string err;
		if (!JsonFileLoader<DZBS_HomeFile>.LoadFile(DZBS_Paths.Home(uid), home, err) || !home)
			return DZBS_Admit.BROKEN; // marker present but unreadable: caution
		// Imposed order: conflict first; an incomplete marker counts as a refusal.
		if (home.conflict || home.map_id == "" || home.port <= 0 || home.ip == "")
			return DZBS_Admit.CONFLICT;
		if (home.map_id == s_Conf.map_id)
			return DZBS_Admit.ACCEPT;
		return DZBS_Admit.REDIRECT;
	}

	// Days since 1970-01-01 for a civil date (Gregorian calendar, leap years included).
	static int DaysFromCivil(int y, int m, int d)
	{
		if (m <= 2)
			y = y - 1;
		int era = y / 400;
		int yoe = y - era * 400;
		int mp = m - 3;
		if (m <= 2)
			mp = m + 9;
		int doy = (153 * mp + 2) / 5 + d - 1;
		int doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
		return era * 146097 + doe - 719468;
	}

	// Server UTC time in epoch seconds.
	static int NowUtc()
	{
		int y, mo, d, h, mi, se;
		GetYearMonthDayUTC(y, mo, d);
		GetHourMinuteSecondUTC(h, mi, se);
		return DaysFromCivil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se;
	}

	// Has the relay beaten recently? File missing or unreadable = unreachable.
	static bool RelayAlive()
	{
		if (!s_Conf || s_Conf.relay_alive_secs <= 0 || !FileExist(DZBS_Paths.RELAY_ALIVE))
			return false;
		DZBS_BeatFile b;
		string err;
		if (!JsonFileLoader<DZBS_BeatFile>.LoadFile(DZBS_Paths.RELAY_ALIVE, b, err) || !b || b.utc <= 0)
			return false;
		int age = NowUtc() - b.utc;
		// Heartbeat too old, or too far in the future (relay clock ahead by more than 120 s): unreachable.
		return age >= -120 && age <= s_Conf.relay_alive_secs;
	}

	// Player without a marker: HELLO if the relay answers (it will set their residence). Relay unreachable:
	// HELLO on the hub, otherwise REDIRECT to the hub (avoids two new characters on two maps).
	// Without a known hub in server.json: HELLO as before.
	protected static int NoMarkerVerdict(out DZBS_HomeFile home)
	{
		if (RelayAlive() || s_Conf.hub_port <= 0 || s_Conf.hub_id == "" || s_Conf.hub_ip == "" || s_Conf.hub_id == s_Conf.map_id)
			return DZBS_Admit.HELLO;
		home = new DZBS_HomeFile();
		home.map_id = s_Conf.hub_id;
		home.ip = s_Conf.hub_ip;
		home.port = s_Conf.hub_port;
		home.name = s_Conf.hub_name;
		Print("[DZBS] relay unreachable, unknown player: redirected to the hub " + home.map_id);
		return DZBS_Admit.REDIRECT;
	}

	// Arrival order of the locked transfer, or null (absent, unreadable, or from another transfer).
	protected static DZBS_ArrivalFile ArrivalOfLock(string uid)
	{
		DZBS_LockFile l = ReadLock(uid);
		if (!l || !FileExist(DZBS_Paths.Arrival(uid)))
			return null;
		DZBS_ArrivalFile a;
		string err;
		if (!JsonFileLoader<DZBS_ArrivalFile>.LoadFile(DZBS_Paths.Arrival(uid), a, err) || !a || a.tid != l.tid)
		{
			Print("[DZBS] arrival order unrelated to the lock of " + uid + ": ignored");
			return null;
		}
		return a;
	}

	static bool IsRefused(string uid)
	{
		return s_Refused.Contains(uid);
	}

	static void ClearRefused(string uid)
	{
		s_Refused.Remove(uid);
		s_Ghosts.Remove(uid);
	}

	// Character not loaded from the database: DayZ creates a TEMPORARY character (never saved, see
	// PlayerDisconnected). The final decision is made once the client has received it (GhostReady).
	// Player without a marker, accepted: the relay sets their residence on this map.
	static void Hello(string uid)
	{
		if (WriteMsg("hello", uid))
			Print("[DZBS] new player " + uid + ": residence " + s_Conf.map_id + " requested from the relay");
	}

	static void OnRefused(PlayerIdentity identity, string uid, int verdict)
	{
		Print("[DZBS] character not loaded (" + verdict.ToString() + "): " + uid + " — temporary character, never saved");
	}

	// Client ready with its temporary character: protected, then decision as soon as possible.
	static void GhostReady(PlayerBase player)
	{
		if (!player || !player.GetIdentity())
			return;
		string uid = player.GetIdentity().GetId();
		if (!IsRefused(uid))
			return;
		player.DZBS_SetProtected(true);
		DZBS_Ghost g = new DZBS_Ghost();
		g.player = player;
		int wait = REFUSE_FALLBACK_MS;
		if (s_Conf && s_Conf.refuse_timeout_ms > 0)
			wait = s_Conf.refuse_timeout_ms;
		g.deadline = GetGame().GetTime() + wait;
		s_Ghosts.Set(uid, g);
		TickGhost(uid, g);
	}

	protected static void TickGhosts()
	{
		TStringArray uids = s_Ghosts.GetKeyArray();
		foreach (string uid : uids)
		{
			TickGhost(uid, s_Ghosts.Get(uid));
		}
	}

	// Re-evaluates admission (the relay may have answered) and sends the trip: to their map, or here
	// itself to reload the real character. Same path as departure through a gate.
	protected static void TickGhost(string uid, DZBS_Ghost g)
	{
		if (!g || !g.player || !g.player.GetIdentity())
		{
			s_Ghosts.Remove(uid);
			return;
		}
		PlayerIdentity id = g.player.GetIdentity();
		DZBS_HomeFile home;
		int v = AdmitImpl(uid, home);
		string ip;
		int port;
		string title;
		string world = s_Conf.WorldOf(s_Conf.map_id);
		int wait = 0;
		switch (v)
		{
			case DZBS_Admit.HELLO:
				title = "Loading your character…";
				break;
			case DZBS_Admit.ACCEPT:
				title = "Loading your character…";
				break;
			case DZBS_Admit.TRANSFER:
				title = "Transfer in progress…";
				wait = s_Conf.retry_ms;
				break;
			case DZBS_Admit.REDIRECT:
				ip = home.ip;
				port = home.port;
				title = "Your character is on " + home.name + "…";
				world = s_Conf.WorldOf(home.map_id);
				break;
			default:
				s_Ghosts.Remove(uid);
				Notify(g.player, DZBS_Status.FORBIDDEN);
				if (s_Kicker)
					GetGame().GetCallQueue(CALL_CATEGORY_GAMEPLAY).CallLater(s_Kicker.Kick, KICK_DELAY_MS, false, g.player, id);
				return;
		}
		if (port <= 0)
		{
			ip = s_Conf.self_ip;
			port = s_Conf.self_port;
		}
		s_Ghosts.Remove(uid);
		Print("[DZBS] perso temporaire " + uid + " : " + title + " (" + ip + ":" + port.ToString() + ")");
		Param7<string, int, string, string, int, int, int> data = new Param7<string, int, string, string, int, int, int>(ip, port, title, world, wait, s_Conf.retry_ms, s_Conf.retry_max);
		GetGame().RPCSingleParam(g.player, DZBS_RPC.TRAVEL, data, true, id);
		if (s_Kicker)
			GetGame().GetCallQueue(CALL_CATEGORY_GAMEPLAY).CallLater(s_Kicker.Kick, KICK_DELAY_MS, false, g.player, id);
	}

	static void Refuse(PlayerIdentity identity, string uid)
	{
		if (identity)
			GetGame().DisconnectPlayer(identity, uid);
	}

	// ── Arrival ──

	// Real ground under the arrival point: first floor or terrain (vertical shot).
	protected static vector Ground(float x, float y, float z, Object ignore)
	{
		float terrain = GetGame().SurfaceY(x, z);
		vector from = Vector(x, Math.Max(y, terrain) + 1.0, z);
		vector to = Vector(x, terrain - 0.5, z);
		vector hit;
		vector dir;
		int comp;
		if (DayZPhysics.RaycastRV(from, to, hit, dir, comp, null, null, ignore, false, false, ObjIntersectGeom))
			return hit;
		return Vector(x, terrain, z);
	}

	static void Arrive(PlayerIdentity identity, PlayerBase player)
	{
		if (!identity || !player)
			return;
		string uid = identity.GetId();
		if (!DZBS_Paths.SafeUid(uid) || !FileExist(DZBS_Paths.Arrival(uid)))
			return;
		DZBS_ArrivalFile a = ArrivalOfLock(uid);
		if (!a)
			return;
		string err;
		// Wake up in a free bed of the arrival gate; without a free bed, at the configured arrival point.
		DZBS_BedSpot spot = FreeBed(a.gate, player);
		if (spot)
		{
			LieOnBed(player, spot);
			s_Wake.Set(uid, true);
		}
		else
		{
			player.SetPosition(Ground(a.x, a.y, a.z, player));
		}
		// The position must be in the database before the ack: otherwise the relay could remove
		// the arrival order while the character is still stored at its old position.
		if (!player.Save())
		{
			Print("[DZBS] arrival not saved, retrying at next connection");
			return;
		}
		DZBS_TidMsg msg = new DZBS_TidMsg();
		msg.uid = uid;
		msg.tid = a.tid;
		string path = DZBS_Paths.OUTBOX + "/arrived_" + uid + "_" + GetGame().GetTime().ToString() + ".json";
		if (!JsonFileLoader<DZBS_TidMsg>.SaveFile(path, msg, err))
		{
			Print("[DZBS] arrival ack not written: " + err);
			return;
		}
		// The arrival order stays in place: the relay removes it when closing, once a save
		// LATER than the ack is observed in the database; the repeated Save() calls cause it.
		// A reconnection before that replays the arrival.
		DZBS_Resave r = new DZBS_Resave();
		r.player = player;
		r.due = GetGame().GetTime() + RESAVE_MS;
		s_Resave.Set(uid, r);
		Print("[DZBS] arrival at gate " + a.gate);
	}
}
