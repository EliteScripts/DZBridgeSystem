// Client hooks: travel screen in the menu, travel time, connection attempts.

modded class MissionGameplay
{
	protected bool m_DZBS_Asleep;          // HUD hidden by us
	protected bool m_DZBS_HudWasHidden;    // state chosen by the player before sleeping
	protected bool m_DZBS_BarWasHidden;

	// Arrival from a trip: black screen (asleep) until the server's READY signal, then wake up.
	// Raised as early as the mission exists: between the loading screen and the character
	// being placed, the camera would otherwise show the map's origin (sea, map edge).
	override void OnInit()
	{
		super.OnInit();
		DZBS_BeginArrival();
	}

	override void OnMissionStart()
	{
		super.OnMissionStart();
		DZBS_BeginArrival();
		DZBS_Client.Clear(); // arrived in game: the travel order is consumed
	}

	protected void DZBS_BeginArrival()
	{
		if (DZBS_Arrival.IsActive() || !DZBS_Client.IsTravelling())
			return;
		DZBS_ClientDest d = DZBS_Client.Read();
		if (d)
			DZBS_Arrival.Begin(d.world, d.title);
	}

	override void OnUpdate(float timeslice)
	{
		super.OnUpdate(timeslice);
		DZBS_Arrival.Update(timeslice);
		DZBS_Eyes.Update(timeslice);
		DZBS_ClientMissile.Update(timeslice);
		DZBS_UpdateSleepHud();
		DZBS_WorldHud.Update(m_HudRootWidget);
	}

	// Asleep (eyes closing, black, wake up): vanilla HUD and travel marker hidden;
	// on waking, the HUD comes back as the player had set it.
	protected void DZBS_UpdateSleepHud()
	{
		bool asleep = DZBS_Eyes.IsDark() || DZBS_Arrival.IsActive();
		if (asleep == m_DZBS_Asleep)
			return;
		IngameHud hud = IngameHud.Cast(GetHud());
		if (!hud || !hud.GetHudVisibility())
			return;
		if (asleep)
		{
			m_DZBS_HudWasHidden = hud.GetHudVisibility().IsContextFlagActive(EHudContextFlags.HUD_HIDE);
			m_DZBS_BarWasHidden = hud.GetHudVisibility().IsContextFlagActive(EHudContextFlags.QUICKBAR_HIDE);
			hud.ShowHudPlayer(false);
			hud.ShowQuickbarPlayer(false);
		}
		else
		{
			hud.ShowHudPlayer(!m_DZBS_HudWasHidden);
			hud.ShowQuickbarPlayer(!m_DZBS_BarWasHidden);
		}
		m_DZBS_Asleep = asleep;
		DZBS_WorldHud.SetHidden(asleep);
	}

	override void OnMissionFinish()
	{
		DZBS_ClientGates.Clear();
		DZBS_ClientSmoke.Clear();
		DZBS_ClientMissile.Clear();
		DZBS_WorldHud.Destroy();
		DZBS_Arrival.End();
		DZBS_Eyes.End();
		super.OnMissionFinish();
	}
}

modded class MissionMainMenu
{
	override void OnInit()
	{
		if (DZBS_Client.IsTravelling())
			m_NoCutscene = true;
		super.OnInit();
		if (DZBS_Client.IsTravelling() && !GetGame().IsLoading())
			GetDayZGame().LoadingShow();
	}

	override void OnUpdate(float timeslice)
	{
		super.OnUpdate(timeslice);
		DZBS_Client.UpdateMenu(timeslice);
	}
}

// During a trip, the main menu stays hidden behind the loading screen.
modded class MainMenu
{
	protected bool m_DZBS_Hidden;

	override void OnShow()
	{
		super.OnShow();
		if (layoutRoot && DZBS_Client.IsTravelling())
		{
			layoutRoot.Show(false);
			m_DZBS_Hidden = true;
		}
	}

	override void Update(float timeslice)
	{
		super.Update(timeslice);
		if (m_DZBS_Hidden && layoutRoot && !DZBS_Client.IsTravelling())
		{
			layoutRoot.Show(true);
			m_DZBS_Hidden = false;
		}
	}
}
