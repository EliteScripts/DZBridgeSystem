// Server hooks: config, gate objects, immediate departure, refusal, save, arrival.

class DZBS_KickerServer : DZBS_Kicker
{
	MissionServer m_Mission;

	void DZBS_KickerServer(MissionServer mission)
	{
		m_Mission = mission;
	}

	override void Kick(PlayerBase player, PlayerIdentity identity)
	{
		if (m_Mission && player && identity)
			m_Mission.DZBS_Disconnect(player, identity);
	}
}

modded class MissionServer
{
	protected float m_DZBS_Acc = 0;
	protected static const float DZBS_TICK_S = 0.5;
	protected static const int DZBS_GATES_DELAY_MS = 1000;

	override void OnInit()
	{
		super.OnInit();
		DZBS_Server.Init();
		DZBS_Server.s_Kicker = new DZBS_KickerServer(this);
	}

	override void OnMissionStart()
	{
		super.OnMissionStart();
		DZBS_Server.SpawnObjects();
	}

	override void OnUpdate(float timeslice)
	{
		super.OnUpdate(timeslice);
		m_DZBS_Acc += timeslice;
		if (m_DZBS_Acc < DZBS_TICK_S)
			return;
		m_DZBS_Acc = 0;
		DZBS_Server.Tick();
	}

	// Departure: immediate exit, without the 15 s disconnect during which the character stays in the world.
	// PlayerDisconnected saves the character, releases the hive, removes the body and cuts the client.
	void DZBS_Disconnect(PlayerBase player, PlayerIdentity identity)
	{
		if (m_LogoutPlayers.Contains(player) || m_NewLogoutPlayers.Contains(player))
			return; // vanilla disconnect already in progress: it handles it
		PlayerDisconnected(player, identity, identity.GetId());
	}

	override void InvokeOnConnect(PlayerBase player, PlayerIdentity identity)
	{
		super.InvokeOnConnect(player, identity);
		if (!player || !identity)
			return;
		// Temporary character: the client must have received it before the travel order.
		if (DZBS_Server.IsRefused(identity.GetId()))
			GetGame().GetCallQueue(CALL_CATEGORY_GAMEPLAY).CallLater(DZBS_Server.GhostReady, DZBS_GATES_DELAY_MS, false, player);
		else
			GetGame().GetCallQueue(CALL_CATEGORY_GAMEPLAY).CallLater(DZBS_Server.SendGates, DZBS_GATES_DELAY_MS, false, player, identity);
	}

	// Admission: outside ACCEPT, the real character is not loaded (useDB = false); the
	// player gets a temporary character, then the travel order as soon as the decision is known.
	// HYPOTHESIS TO VERIFY IN GAME: useDB = false creates no row in players.db.
	override void OnClientPrepareEvent(PlayerIdentity identity, out bool useDB, out vector pos, out float yaw, out int preloadTimeout)
	{
		super.OnClientPrepareEvent(identity, useDB, pos, yaw, preloadTimeout);
		if (!identity)
			return;
		string uid = identity.GetId();
		DZBS_HomeFile home;
		int verdict = DZBS_Server.Admit(uid, home);
		if (verdict == DZBS_Admit.HELLO)
			DZBS_Server.Hello(uid);
		if (DZBS_Server.Accepted(verdict))
			return;
		useDB = false; // real character NOT loaded: DayZ creates a temporary character, never saved
		DZBS_Server.OnRefused(identity, uid, verdict);
	}

	override PlayerBase OnClientNewEvent(PlayerIdentity identity, vector pos, ParamsReadContext ctx)
	{
		// Refused: no character. The cut is already scheduled (the redirect RPC must arrive).
		return super.OnClientNewEvent(identity, pos, ctx);
	}

	override void OnClientReadyEvent(PlayerIdentity identity, PlayerBase player)
	{
		super.OnClientReadyEvent(identity, player);
		if (identity && DZBS_Server.IsRefused(identity.GetId()))
			return; // temporary character (should not happen here: useDB = false)
		DZBS_Server.Arrive(identity, player);
	}

	// Vanilla dereferences `player` without a check: a refused client has none.
	override void OnClientDisconnectedEvent(PlayerIdentity identity, PlayerBase player, int logoutTime, bool authFailed)
	{
		if (identity && DZBS_Server.IsRefused(identity.GetId()))
		{
			PlayerDisconnected(player, identity, identity.GetId());
			return;
		}
		if (!player)
			return;
		super.OnClientDisconnectedEvent(identity, player, logoutTime, authFailed);
	}

	override void PlayerDisconnected(PlayerBase player, PlayerIdentity identity, string uid)
	{
		// Refused: NEVER a save (a possible character would be new and would overwrite or duplicate).
		if (DZBS_Server.IsRefused(uid))
		{
			DZBS_Server.ClearRefused(uid);
			if (player)
			{
				Print("[DZBS] temporary character deleted without saving: " + uid);
				player.ReleaseNetworkControls();
				player.Delete();
			}
			if (identity)
				GetGame().DisconnectPlayer(identity, uid);
			return;
		}
		// State evaluated BEFORE: super saves then removes the body (the character may disappear).
		bool savable = DZBS_Server.Savable(player);
		if (player)
			player.DZBS_SetProtected(false);
		super.PlayerDisconnected(player, identity, uid);
		DZBS_Server.Disconnected(uid, savable);
	}
}
