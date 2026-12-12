// PlayerBase extension: combat, delay, zone protection (server); orders received (client).
modded class PlayerBase
{
	protected int m_DZBS_LastHit = -1;
	protected int m_DZBS_LastRequest = -1;
	bool m_DZBS_Protected; // damage disabled BY US (we only re-enable what we disabled)

	override void SetActions(out TInputActionMap InputActionMap)
	{
		super.SetActions(InputActionMap);
		AddAction(DZBS_ActionTravel, InputActionMap);
		AddAction(DZBS_ActionLaunchMissile, InputActionMap);
	}

	// In a contaminated zone (vanilla counter, server): no sleeping.
	bool DZBS_InDanger()
	{
		return m_ContaminatedAreaCount > 0;
	}

	bool DZBS_InCombat(int window_ms)
	{
		return m_DZBS_LastHit >= 0 && GetGame().GetTime() - m_DZBS_LastHit < window_ms;
	}

	// Hit since instant `t` (GetTime): cancels a departure in progress.
	bool DZBS_HitSince(int t)
	{
		return m_DZBS_LastHit >= 0 && m_DZBS_LastHit >= t;
	}

	bool DZBS_OnCooldown(int cooldown_ms)
	{
		return m_DZBS_LastRequest >= 0 && GetGame().GetTime() - m_DZBS_LastRequest < cooldown_ms;
	}

	void DZBS_MarkRequest()
	{
		m_DZBS_LastRequest = GetGame().GetTime();
	}

	void DZBS_SetProtected(bool on)
	{
		if (on == m_DZBS_Protected)
			return;
		m_DZBS_Protected = on;
		SetAllowDamage(!on);
	}

	override void EEHitBy(TotalDamageResult damageResult, int damageType, EntityAI source, int component, string dmgZone, string ammo, vector modelPos, float speedCoef)
	{
		super.EEHitBy(damageResult, damageType, source, component, dmgZone, ammo, modelPos, speedCoef);
		if (GetGame().IsDedicatedServer())
			m_DZBS_LastHit = GetGame().GetTime();
	}

	override void OnRPC(PlayerIdentity sender, int rpc_type, ParamsReadContext ctx)
	{
		super.OnRPC(sender, rpc_type, ctx);
		// Server orders only: the server never accepts these RPCs from a client.
		if (GetGame().IsDedicatedServer())
			return;
		switch (rpc_type)
		{
			case DZBS_RPC.TRAVEL:
				Param7<string, int, string, string, int, int, int> t;
				DZBS_WorldHud.Stop();
				DZBS_Eyes.Close(0, 0.4); // asleep: black before the cut (KICK_DELAY_MS)
				if (ctx.Read(t))
					DZBS_Client.Travel(t.param1, t.param2, t.param3, t.param4, t.param5, t.param6, t.param7);
				break;
			case DZBS_RPC.READY:
				DZBS_Arrival.Ready();
				break;
			case DZBS_RPC.GATES:
				DZBS_ClientGates.Receive(ctx);
				break;
			case DZBS_RPC.EMOTE:
				Param1<int> e;
				if (ctx.Read(e))
					DZBS_LieDown.Start(e.param1);
				break;
			case DZBS_RPC.COUNTDOWN:
				Param2<string, int> c;
				if (ctx.Read(c))
				{
					DZBS_WorldHud.Start(c.param2);
					// The eyes close during the last seconds lying down.
					DZBS_Eyes.Close(Math.Max(0, c.param2 - DZBS_Eyes.CLOSE_MS) / 1000.0, DZBS_Eyes.CLOSE_MS / 1000.0);
				}
				break;
			case DZBS_RPC.SMOKE:
				Param3<string, vector, bool> sm;
				if (ctx.Read(sm))
					DZBS_ClientSmoke.Set(sm.param1, sm.param2, sm.param3);
				break;
			case DZBS_RPC.MISSILE:
				Param2<vector, float> ms;
				if (ctx.Read(ms))
					DZBS_ClientMissile.Launch(ms.param1, ms.param2);
				break;
			case DZBS_RPC.STATUS:
				Param1<int> s;
				if (ctx.Read(s))
					DZBS_WorldHud.Flash(s.param1);
				break;
			case DZBS_RPC.CANCEL:
				DZBS_WorldHud.Stop();
				DZBS_Eyes.Open(0.8); // awake before leaving
				DZBS_LieDown.Stop();
				if (GetEmoteManager() && GetEmoteManager().IsEmotePlaying())
					GetEmoteManager().ServerRequestEmoteCancel();
				break;
		}
	}
}

// Lying down on the bed (client). A vanilla emote is refused while an action, a stance change,
// an inventory operation or the arrival loading is in progress: it is retried until it plays,
// then never again (the player gets up on their own).
class DZBS_LieDown
{
	protected static const int PERIOD_MS = 250;
	protected static const int TRIES = 40; // 10 s
	protected static ref DZBS_LieDown s_Self;
	protected int m_Id;
	protected int m_Left;
	protected int m_StowTries;
	protected static const int STOW_TRIES = 8; // 2 s to put the item away

	static void Start(int id)
	{
		if (!s_Self)
			s_Self = new DZBS_LieDown();
		s_Self.m_Id = id;
		s_Self.m_Left = TRIES;
		s_Self.m_StowTries = 0;
		Print("[DZBS] lie down requested (emote " + id + ")");
		GetGame().GetCallQueue(CALL_CATEGORY_GUI).Remove(s_Self.Tick);
		s_Self.Tick();
	}

	static void Stop()
	{
		if (!s_Self)
			return;
		s_Self.m_Left = 0;
		GetGame().GetCallQueue(CALL_CATEGORY_GUI).Remove(s_Self.Tick);
	}

	void Tick()
	{
		if (m_Left <= 0)
			return;
		m_Left--;
		PlayerBase p = PlayerBase.Cast(GetGame().GetPlayer());
		if (p && p.GetEmoteManager())
		{
			if (p.GetEmoteManager().IsEmotePlaying())
			{
				m_Left = 0; // lying down: done
				return;
			}
			EntityAI held = p.GetItemInHands();
			if (held)
			{
				// The lying emote needs empty hands: put the item away (shoulder
				// slot, belt or cargo). Never dropped: no room means it stays in hand.
				if (m_StowTries < STOW_TRIES && !p.GetDayZPlayerInventory().IsProcessing())
				{
					m_StowTries++;
					if (p.PredictiveTakeEntityToInventory(FindInventoryLocationType.ATTACHMENT | FindInventoryLocationType.CARGO, held))
						Print("[DZBS] lie down: item in hands put away");
				}
				else if (m_StowTries >= STOW_TRIES)
				{
					// No room for it: lie on the belly, item kept in hand.
					HumanCommandMove cm = p.GetCommand_Move();
					if (cm)
						cm.ForceStance(DayZPlayerConstants.STANCEIDX_PRONE);
					Print("[DZBS] lie down: no room for the item in hands, prone instead");
					m_Left = 0;
					return;
				}
			}
			else if (p.GetEmoteManager().CanPlayEmote(m_Id))
				p.GetEmoteManager().CreateEmoteCBFromMenu(m_Id);
			else if (m_Left % 8 == 0)
			{
				// Diagnostic: why the game refuses (action, stance, inventory).
				bool action = false;
				if (p.GetCommand_Action() || p.GetCommandModifier_Action())
					action = true;
				bool stance = DayZPlayerUtils.PlayerCanChangeStance(p, DayZPlayerConstants.STANCEIDX_CROUCH);
				bool inv = p.GetDayZPlayerInventory().IsProcessing();
				string why = "action=" + action.ToString();
				why += " stanceOK=" + stance.ToString() + " inventory=" + inv.ToString();
				Print("[DZBS] lie down refused, retrying: " + why);
			}
		}
		else if (m_Left % 8 == 0)
			Print("[DZBS] lie down: no player yet");
		if (m_Left == 0)
			Print("[DZBS] lie down: given up after 10 s");
		GetGame().GetCallQueue(CALL_CATEGORY_GUI).CallLater(Tick, PERIOD_MS, false);
	}
}
