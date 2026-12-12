// Inter-map missile (optional feature). Uses the game's own SCUD model (Nasdara data).
// Step 1: launch on one map (countdown smoke, lift-off, flame, trail). The flight towards
// another map comes later.

class DZBS_Missile
{
	// SCUD model: lies along its z axis, nose towards -z; tail centre measured at this point.
	static const vector TAIL = "0.022 2.0078 5.160";
	protected static float s_Countdown = 20;  // smoke growing at the foot of the missile ([missile] countdown_secs)
	protected static float s_Reload = 300;    // a new missile stands on the site after this delay ([missile] reload_secs)
	static const float REACH_M = 8;        // the action is offered this close to the tail

	protected static ref map<Object, vector> s_Sites;   // standing missile → tail on the ground
	protected static ref array<vector> s_Busy;           // sites in countdown or reloading

	static void Configure(float countdown, float reload)
	{
		s_Countdown = countdown;
		s_Reload = reload;
	}

	// Upright SCUD, tail on the ground at `ground`: model -z (nose) points up.
	static void PlaceUpright(Object o, vector ground)
	{
		vector m[4];
		m[0] = "1 0 0";
		m[1] = "0 0 1";
		m[2] = "0 -1 0";
		m[3] = ground - (m[0] * TAIL[0] + m[1] * TAIL[1] + m[2] * TAIL[2]);
		o.SetTransform(m);
	}

	// Tail of a standing missile, from the object itself (client and server).
	static vector TailOf(Object o)
	{
		return o.ModelToWorld(TAIL);
	}

	static bool IsMissile(Object o)
	{
		return o && o.IsKindOf("DZBS_SCUD");
	}

	// Server: a launch site, the missile standing with its tail on the ground at `ground`.
	static void SpawnSite(vector ground)
	{
		if (!s_Sites)
			s_Sites = new map<Object, vector>;
		Object o = GetGame().CreateObjectEx("DZBS_SCUD", ground, ECE_CREATEPHYSICS | ECE_KEEPHEIGHT | ECE_NOSURFACEALIGN);
		if (!o)
		{
			Print("[DZBS] missile: DZBS_SCUD could not be created");
			return;
		}
		PlaceUpright(o, ground);
		s_Sites.Set(o, ground);
		Print("[DZBS] missile standing at " + ground.ToString());
	}

	// Server: a launch base from [[missile.sites]] (always far from the gates, checked by the
	// relay's config): the missile, its launch control building behind it and a fuel tank.
	static void SpawnBase(string name, vector foot, float heading)
	{
		foot[1] = GetGame().SurfaceY(foot[0], foot[2]);
		vector fwd = Vector(heading, 0, 0).AnglesToVector();
		vector right = Vector(fwd[2], 0, -fwd[0]);
		SpawnSite(foot);
		Decor("Land_RocketBase_LaunchControl", foot - fwd * 40, heading);
		Decor("Land_RocketBase_FuelTank", foot + right * 25 - fwd * 10, heading + 90);
		Print("[DZBS] missile base \"" + name + "\" at " + foot.ToString());
	}

	protected static void Decor(string type, vector at, float heading)
	{
		at[1] = GetGame().SurfaceY(at[0], at[2]);
		Object o = GetGame().CreateObjectEx(type, at, ECE_CREATEPHYSICS | ECE_UPDATEPATHGRAPH);
		if (!o)
		{
			Print("[DZBS] missile base: " + type + " could not be created");
			return;
		}
		o.SetOrientation(Vector(heading, 0, 0));
		o.SetPosition(at);
	}

	// Server: a player asked for the launch. Everything is checked here.
	static void RequestLaunch(PlayerBase player, Object o)
	{
		if (!s_Sites || !player || !o || !s_Sites.Contains(o))
			return;
		vector ground = s_Sites.Get(o);
		if (vector.Distance(player.GetPosition(), ground) > REACH_M)
			return;
		if (!s_Busy)
			s_Busy = new array<vector>;
		if (s_Busy.Find(ground) >= 0)
			return;
		s_Busy.Insert(ground);
		Print("[DZBS] missile launched by " + player.GetIdentity().GetName() + " at " + ground.ToString());
		array<Man> players = new array<Man>;
		GetGame().GetPlayers(players);
		foreach (Man m : players)
		{
			PlayerBase pb = PlayerBase.Cast(m);
			if (pb && pb.GetIdentity())
				GetGame().RPCSingleParam(pb, DZBS_RPC.MISSILE, new Param2<vector, float>(ground, s_Countdown), true, pb.GetIdentity());
		}
		// Ignition: the standing missile leaves; each client flies its own copy from here.
		GetGame().GetCallQueue(CALL_CATEGORY_GAMEPLAY).CallLater(Ignite, s_Countdown * 1000, false, o);
		GetGame().GetCallQueue(CALL_CATEGORY_GAMEPLAY).CallLater(Reload, (s_Countdown + s_Reload) * 1000, false, ground);
	}

	protected static void Ignite(Object o)
	{
		if (s_Sites && o)
		{
			s_Sites.Remove(o);
			GetGame().ObjectDelete(o);
		}
	}

	protected static void Reload(vector ground)
	{
		if (s_Busy)
			s_Busy.RemoveItem(ground);
		SpawnSite(ground);
	}
}

// Client: the launch seen by this player. Pure visuals, computed locally from the start
// time: countdown smoke, then the missile climbs with a flame and leaves a trail.
class DZBS_ClientMissile
{
	static const float CLIMB_ACCEL = 4.0;   // m/s², slow lift-off that keeps speeding up
	static const float FLIGHT_S = 40;       // then out of sight
	static const float SMOKE_EVERY_S = 1.5; // countdown: one more smoke at the foot
	static const float TRAIL_EVERY_S = 0.3; // flight: one puff behind the tail
	static const float SMOKE_AFTER_S = 25;  // the foot smoke stays this long after lift-off

	protected static ref array<ref DZBS_ClientMissile> s_All;

	protected vector m_Ground;
	protected float m_T;          // seconds since the countdown started
	protected float m_Countdown;
	protected float m_NextSmoke;
	protected float m_NextTrail;
	protected Object m_Missile;   // local copy, from ignition
	protected Particle m_Flame;
	protected ref array<Particle> m_Smokes = new array<Particle>;
	protected ref array<Particle> m_Trail = new array<Particle>;

	static void Launch(vector ground, float countdown)
	{
		if (!s_All)
			s_All = new array<ref DZBS_ClientMissile>;
		DZBS_ClientMissile c = new DZBS_ClientMissile();
		c.m_Ground = ground;
		c.m_Countdown = countdown;
		s_All.Insert(c);
	}

	static void Update(float dt)
	{
		if (!s_All)
			return;
		for (int i = s_All.Count() - 1; i >= 0; i--)
		{
			if (!s_All[i].Tick(dt))
			{
				s_All[i].Stop();
				s_All.Remove(i);
			}
		}
	}

	static void Clear()
	{
		if (!s_All)
			return;
		foreach (DZBS_ClientMissile c : s_All)
			c.Stop();
		s_All.Clear();
	}

	// false: finished.
	protected bool Tick(float dt)
	{
		m_T += dt;
		if (m_T < m_Countdown)
		{
			// Smoke growing at the foot: one more source, a little further out each time.
			if (m_T >= m_NextSmoke)
			{
				m_NextSmoke += SMOKE_EVERY_S;
				float r = 1.0 + m_Smokes.Count() * 0.4;
				float a = Math.RandomFloat(0, Math.PI2);
				vector p = m_Ground + Vector(Math.Cos(a) * r, 0, Math.Sin(a) * r);
				p[1] = GetGame().SurfaceY(p[0], p[2]);
				Play(m_Smokes, ParticleList.GRENADE_RDG2_WHITE_LOOP, p);
			}
			return true;
		}
		float t = m_T - m_Countdown;
		if (!m_Missile && t < FLIGHT_S)
		{
			m_Missile = GetGame().CreateObjectEx("DZBS_SCUD", m_Ground, ECE_LOCAL | ECE_KEEPHEIGHT | ECE_NOSURFACEALIGN);
			m_Flame = ParticleManager.GetInstance().PlayInWorld(ParticleList.ROADFLARE_BURNING_MAIN, m_Ground);
			m_NextTrail = 0;
		}
		if (m_Missile && t < FLIGHT_S)
		{
			vector tail = m_Ground + Vector(0, 0.5 * CLIMB_ACCEL * t * t, 0);
			DZBS_Missile.PlaceUpright(m_Missile, tail);
			if (m_Flame)
				m_Flame.SetPosition(tail);
			if (t >= m_NextTrail)
			{
				m_NextTrail += TRAIL_EVERY_S;
				Play(m_Trail, ParticleList.GRENADE_RDG2_WHITE_START, tail);
			}
			return true;
		}
		if (m_Missile)
		{
			GetGame().ObjectDelete(m_Missile);
			m_Missile = null;
			if (m_Flame)
				m_Flame.Stop();
			m_Flame = null;
		}
		return t < FLIGHT_S + SMOKE_AFTER_S;
	}

	protected static void Play(array<Particle> into, int id, vector pos)
	{
		Particle p = ParticleManager.GetInstance().PlayInWorld(id, pos);
		if (p)
			into.Insert(p);
	}

	protected void Stop()
	{
		if (m_Missile)
			GetGame().ObjectDelete(m_Missile);
		m_Missile = null;
		if (m_Flame)
			m_Flame.Stop();
		foreach (Particle s : m_Smokes)
		{
			if (s)
				s.Stop();
		}
		foreach (Particle tr : m_Trail)
		{
			if (tr)
				tr.Stop();
		}
		m_Smokes.Clear();
		m_Trail.Clear();
	}
}

// "Launch the missile" action: aiming at a standing missile, close to its tail.
class DZBS_ActionLaunchMissile : ActionInteractBase
{
	void DZBS_ActionLaunchMissile()
	{
		m_CommandUID = DayZPlayerConstants.CMD_ACTIONMOD_INTERACTONCE;
		m_StanceMask = DayZPlayerConstants.STANCEMASK_ERECT | DayZPlayerConstants.STANCEMASK_CROUCH;
		m_FullBody = false;
	}

	override void CreateConditionComponents()
	{
		m_ConditionItem = new CCINone;
		m_ConditionTarget = new CCTNone;
	}

	override string GetText() { return "#STR_DZBS_MISSILE_LAUNCH"; }
	override bool HasProgress() { return false; }

	override bool ActionCondition(PlayerBase player, ActionTarget target, ItemBase item)
	{
		if (!player || !player.IsAlive() || player.IsInVehicle() || player.IsRestrained() || !target)
			return false;
		Object o = target.GetObject();
		if (!DZBS_Missile.IsMissile(o))
			return false;
		return vector.Distance(player.GetPosition(), DZBS_Missile.TailOf(o)) <= DZBS_Missile.REACH_M;
	}

	override void OnExecuteServer(ActionData action_data)
	{
		PlayerBase player = PlayerBase.Cast(action_data.m_Player);
		if (player && action_data.m_Target)
			DZBS_Missile.RequestLaunch(player, action_data.m_Target.GetObject());
	}
}
