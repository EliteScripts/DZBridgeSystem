// Carrier of the occupancy smoke (default bed of a gate without decor): variable
// synchronised server → clients, vanilla smoke-grenade particle played client-side
// only (no pickable object, nothing to duplicate).
class DZBS_SmokeHost extends House
{
	protected bool m_DZBS_Smoke;
	protected float m_DZBS_OffX;
	protected float m_DZBS_OffY;
	protected float m_DZBS_OffZ;
	protected Particle m_DZBS_Fx; // client only

	void DZBS_SmokeHost()
	{
		RegisterNetSyncVariableBool("m_DZBS_Smoke");
		RegisterNetSyncVariableFloat("m_DZBS_OffX", -50, 50, 2);
		RegisterNetSyncVariableFloat("m_DZBS_OffY", -50, 50, 2);
		RegisterNetSyncVariableFloat("m_DZBS_OffZ", -50, 50, 2);
	}

	// Server: smoke offset (once, at placement).
	void DZBS_SetSmokeOffset(float x, float y, float z)
	{
		m_DZBS_OffX = x;
		m_DZBS_OffY = y;
		m_DZBS_OffZ = z;
		SetSynchDirty();
	}

	// Server: turns the smoke on or off for all clients (nothing if unchanged).
	void DZBS_SetSmoke(bool on)
	{
		if (m_DZBS_Smoke == on)
			return;
		m_DZBS_Smoke = on;
		SetSynchDirty();
	}

	override void OnVariablesSynchronized()
	{
		super.OnVariablesSynchronized();
		DZBS_RefreshSmoke();
	}

	override void EEDelete(EntityAI parent)
	{
		DZBS_StopSmoke();
		super.EEDelete(parent);
	}

	protected void DZBS_RefreshSmoke()
	{
		if (m_DZBS_Smoke)
		{
			if (!m_DZBS_Fx)
			{
				#ifndef SERVER
				// Red M18 grenade smoke in a loop, placed in the object's frame, rising vertically.
				m_DZBS_Fx = ParticleManager.GetInstance().PlayOnObject(ParticleList.GRENADE_M18_RED_LOOP, this, Vector(m_DZBS_OffX, m_DZBS_OffY, m_DZBS_OffZ), vector.Zero, true);
				#endif
			}
		}
		else
		{
			DZBS_StopSmoke();
		}
	}

	protected void DZBS_StopSmoke()
	{
		if (m_DZBS_Fx)
		{
			m_DZBS_Fx.Stop();
			m_DZBS_Fx = null;
		}
	}
}

// Default bed of a gate without decor (dzbs_<map>.json): the player falls asleep and wakes up on it.
class DZBS_Bed extends DZBS_SmokeHost
{
}

// Occupancy smoke on its carrier (default bed of a gate without decor).
class DZBS_Smoke
{
	static bool IsHost(Object o)
	{
		return DZBS_SmokeHost.Cast(o) != null;
	}

	static void Offset(Object o, float y)
	{
		DZBS_SmokeHost h = DZBS_SmokeHost.Cast(o);
		if (h)
			h.DZBS_SetSmokeOffset(0, y, 0);
	}

	static void Set(Object o, bool on)
	{
		DZBS_SmokeHost h = DZBS_SmokeHost.Cast(o);
		if (h)
			h.DZBS_SetSmoke(on);
	}
}

// Bed decor: truck wreck (vanilla model, static).
class DZBS_Wreck extends House
{
}

// Client: red occupancy smoke of the decor gates, played in the world at the position the
// server sends (where the export's barrel stood, next to the building).
class DZBS_ClientSmoke
{
	protected static ref map<string, Particle> s_Fx = new map<string, Particle>();

	static void Set(string gate, vector pos, bool on)
	{
		Particle fx;
		bool has = s_Fx.Find(gate, fx) && fx;
		if (on && !has)
			s_Fx.Set(gate, ParticleManager.GetInstance().PlayInWorld(ParticleList.GRENADE_M18_RED_LOOP, pos));
		else if (!on && has)
		{
			fx.Stop();
			s_Fx.Remove(gate);
		}
	}

	static void Clear()
	{
		foreach (string g, Particle fx : s_Fx)
		{
			if (fx)
				fx.Stop();
		}
		s_Fx.Clear();
	}
}
